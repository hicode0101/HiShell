//! SSH 会话生命周期 + SFTP 服务 + 传输引擎

pub mod forward;
pub mod manager;
pub mod transport;

pub use manager::SessionManager;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use russh::ChannelMsg;
use russh_sftp::client::SftpSession;
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

use crate::error::{AppError, AppResult};
use crate::profile_store::Profile;

pub use manager::{SessionHandle, SessionShared};

/// 全局会话管理器（tauri State）
pub struct Sessions(pub Arc<SessionManager>);

/// 全局传输管理器（tauri State）
pub struct Transfers(pub Arc<TransferManager>);

fn emit_status(app: &AppHandle, sid: u32, status: &str, message: Option<&str>) {
    let _ = app.emit("ssh-status", serde_json::json!({ "sid": sid, "status": status, "message": message }));
}

/// 发起连接：立即返回 sid，连接过程异步执行（状态经 ssh-status 事件推送）。
/// 会话句柄在连接前就注册进管理器——否则握手期 hostkey/密码提示的应答无法送达。
pub fn spawn_connect(app: AppHandle, mgr: Arc<SessionManager>, profile: Profile) -> u32 {
    let sid = manager::next_sid();
    crate::logger::log(&format!("ssh_connect sid={sid} profile={} -> {}:{} user={}", profile.id, profile.host, profile.port, profile.username));
    tokio::spawn(async move {
        match run_session(app.clone(), mgr.clone(), sid, profile).await {
            Ok(()) => {}
            Err(e) => {
                // 连接失败：清理注册并通知前端（前端在终端内展示原因）
                cleanup_session(&mgr, sid, &app, &e.to_string());
            }
        }
    });
    sid
}

async fn run_session(app: AppHandle, mgr: Arc<SessionManager>, sid: u32, profile: Profile) -> AppResult<()> {
    let app_for_emit = app.clone();
    let shared = Arc::new(SessionShared {
        sid,
        profile_id: profile.id.clone(),
        emit: Arc::new(move |event: &str, payload: serde_json::Value| {
            let _ = app_for_emit.emit(event, payload);
        }),
        host: profile.host.clone(),
        port: profile.port,
        user: profile.username.clone(),
        password: Mutex::new(None),
        known_hosts: manager::KNOWN_HOSTS,
        pending: Mutex::new(std::collections::HashMap::new()),
        forwarded_tx: Mutex::new(None),
        closed: AtomicBool::new(false),
        auto_accept_hostkey: false,
    });

    // 先注册（handle 稍后填充），保证提示应答通道可用
    let (write_tx, mut write_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (resize_tx, mut resize_rx) = mpsc::unbounded_channel::<(u32, u32)>();
    let session = Arc::new(SessionHandle {
        sid,
        profile_id: profile.id.clone(),
        shared: shared.clone(),
        handle: Arc::new(tokio::sync::Mutex::new(None)),
        closed: AtomicBool::new(false),
        write_tx,
        forwards: Arc::new(forward::ForwardManager::new()),
        sftp: Mutex::new(None),
        resize_tx,
        is_alias: false,
    });
    mgr.insert(session.clone());

    // 连接 + 认证（含 hostkey / 密码 / KI 前端交互）；连接期间可被“断开”取消
    tokio::select! {
        r = manager::connect_and_auth(shared.clone(), profile.clone()) => {
            *session.handle.lock().await = Some(r?);
        }
        _ = async {
            loop {
                if session.closed.load(Ordering::Relaxed) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        } => {
            return Err(AppError::Cancelled);
        }
    }

    // 远程转发入站通道
    let (fwd_tx, fwd_rx) = mpsc::unbounded_channel();
    *shared.forwarded_tx.lock().unwrap() = Some(fwd_tx);

    // 打开 shell 通道（PTY + shell），语义对齐 Tabby openShellChannel
    crate::logger::log(&format!("sid={sid} 认证成功，打开 shell 通道"));
    let shell_channel = {
        let mut guard = session.handle.lock().await;
        let handle = guard.as_mut().ok_or_else(|| AppError::msg("会话未连接"))?;
        let channel = handle.channel_open_session().await?;
        channel
            .request_pty(true, &profile.term, 80, 24, 0, 0, &[])
            .await
            .map_err(|e| AppError::msg(format!("PTY 请求失败: {e}")))?;
        channel
            .request_shell(true)
            .await
            .map_err(|e| AppError::msg(format!("shell 请求失败: {e}")))?;
        channel
    };

    // 写入序列化：make_writer 返回独立写端（先建 writer，再移交通道给数据泵）
    let mut writer = shell_channel.make_writer();
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        while let Some(bytes) = write_rx.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });

    // 会话级远程转发分发器
    tokio::spawn(forward::spawn_remote_dispatcher(session.clone(), fwd_rx));

    // 自动应用 profile 中预置的端口转发规则（对齐 Tabby 连接后恢复 forwardedPorts）
    for rule in profile.forwarded_ports.clone() {
        let _ = forward::start(session.clone(), rule).await;
    }

    crate::logger::log(&format!("sid={sid} shell 通道就绪，通知前端 connected"));
    emit_status(&app, sid, "connected", None);

    // 数据泵：读取 shell 通道 → 前端（ssh-data 事件，base64），并处理 resize
    pump_channel(app.clone(), session.clone(), shell_channel, resize_rx).await;

    cleanup_session(&mgr, sid, &app, "会话已关闭");
    Ok(())
}

/// 在已连接的会话上开一个新 shell 通道（"复制 SSH 隧道"）：
/// 复用同一条 SSH 连接（不重新握手），共享提示上下文与端口转发。
/// 返回新 sid，终端数据经 ssh-data 事件按新 sid 推送。
pub async fn open_shell_alias(
    app: AppHandle,
    mgr: Arc<SessionManager>,
    parent: Arc<SessionHandle>,
) -> AppResult<u32> {
    {
        let guard = parent.handle.lock().await;
        if guard.is_none() {
            return Err(AppError::msg("会话未连接"));
        }
    }
    let term = crate::profile_store::resolve(&parent.profile_id)
        .map(|p| p.term)
        .unwrap_or_else(|| "xterm-256color".into());

    let new_sid = manager::next_sid();
    crate::logger::log(&format!("sid={new_sid} 复制 SSH 隧道（父 sid={}）", parent.sid));

    let (write_tx, mut write_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (resize_tx, resize_rx) = mpsc::unbounded_channel::<(u32, u32)>();
    let alias = Arc::new(SessionHandle {
        sid: new_sid,
        profile_id: parent.profile_id.clone(),
        shared: parent.shared.clone(),     // 同一条连接的共享上下文（含 closed 联动）
        handle: parent.handle.clone(),     // 复用同一 russh 连接，不重新握手
        closed: AtomicBool::new(false),
        write_tx,
        forwards: parent.forwards.clone(), // 共用端口转发
        sftp: Mutex::new(None),
        resize_tx,
        is_alias: true,
    });
    mgr.insert(alias.clone());

    // 在共享连接上打开新 shell 通道（PTY + shell）
    let shell_channel = {
        let mut guard = alias.handle.lock().await;
        let handle = guard.as_mut().ok_or_else(|| AppError::msg("会话未连接"))?;
        let channel = handle.channel_open_session().await?;
        channel
            .request_pty(true, &term, 80, 24, 0, 0, &[])
            .await
            .map_err(|e| AppError::msg(format!("PTY 请求失败: {e}")))?;
        channel
            .request_shell(true)
            .await
            .map_err(|e| AppError::msg(format!("shell 请求失败: {e}")))?;
        channel
    };

    // 写入序列化
    let mut writer = shell_channel.make_writer();
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        while let Some(bytes) = write_rx.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });

    emit_status(&app, new_sid, "connected", None);

    // 数据泵：通道结束（自身关闭 / 父连接断开）后仅清理别名注册，不动共享转发
    tokio::spawn(async move {
        pump_channel(app.clone(), alias.clone(), shell_channel, resize_rx).await;
        cleanup_session(&mgr, new_sid, &app, "会话已关闭");
    });

    Ok(new_sid)
}

/// 数据泵：通道 → 前端（ssh-data 事件，base64），并处理 resize 请求
async fn pump_channel(
    app: AppHandle,
    session: Arc<SessionHandle>,
    mut channel: russh::Channel<russh::client::Msg>,
    mut resize_rx: mpsc::UnboundedReceiver<(u32, u32)>,
) {
    let sid = session.sid;
    crate::logger::log(&format!("sid={sid} 数据泵启动"));
    let mut data_count: u64 = 0;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_millis(300)) => {
                // 自身关闭，或共享连接断开（父会话断开时别名一并掉线）
                if session.closed.load(Ordering::Relaxed) {
                    crate::logger::log(&format!("sid={sid} 诊断：session.closed 被置位"));
                    break
                }
                if session.shared.closed.load(Ordering::Relaxed) {
                    crate::logger::log(&format!("sid={sid} 诊断：shared.closed 被置位"));
                    break
                }
            }
            Some((cols, rows)) = resize_rx.recv() => {
                let _ = channel.window_change(cols, rows, 0, 0).await;
            }
            msg = channel.wait() => {
                match msg {
                    Some(ChannelMsg::Data { ref data }) => {
                        data_count += 1;
                        if data_count == 1 {
                            crate::logger::log(&format!("sid={sid} 收到首块数据 {} 字节", data.len()));
                        }
                        let _ = app.emit("ssh-data", serde_json::json!({
                            "sid": sid,
                            "data": base64::engine::general_purpose::STANDARD.encode(data),
                        }));
                    }
                    Some(ChannelMsg::ExtendedData { ref data, .. }) => {
                        let _ = app.emit("ssh-data", serde_json::json!({
                            "sid": sid,
                            "data": base64::engine::general_purpose::STANDARD.encode(data),
                        }));
                    }
                    Some(ChannelMsg::Eof) => {
                        crate::logger::log(&format!("sid={sid} 诊断：服务器发来通道 EOF（共 {data_count} 块数据）"));
                        break
                    }
                    Some(ChannelMsg::Close) => {
                        crate::logger::log(&format!("sid={sid} 诊断：服务器发来通道 Close（共 {data_count} 块数据）"));
                        break
                    }
                    None => {
                        crate::logger::log(&format!("sid={sid} 诊断：通道 wait() 返回 None（共 {data_count} 块数据）"));
                        break
                    }
                    _ => {}
                }
            }
        }
    }
}

/// 清理会话（状态通知 + 停转发 + 移除注册）。
/// 别名会话（复制 SSH 隧道）与父会话共享转发管理器：只摘除自身注册，
/// 不停止共享的转发（父会话断开时统一停止）。
pub fn cleanup_session(mgr: &Arc<SessionManager>, sid: u32, app: &AppHandle, message: &str) {
    if let Some(session) = mgr.remove(sid) {
        session.closed.store(true, Ordering::Relaxed);
        let handle = session.handle.clone();
        let forwards = session.forwards.clone();
        let is_alias = session.is_alias;
        tauri::async_runtime::spawn(async move {
            if !is_alias {
                forwards.stop_all(&handle).await;
            }
        });
    }
    emit_status(app, sid, "disconnected", Some(message));
}

/// SFTP 会话访问（懒创建，每会话缓存）
pub struct SftpSlot(pub Mutex<Option<Arc<SftpSession>>>);

pub async fn get_sftp(session: &Arc<SessionHandle>) -> AppResult<Arc<SftpSession>> {
    {
        let slot = session.sftp.lock().unwrap();
        if let Some(s) = slot.as_ref() {
            return Ok(s.clone());
        }
    }
    let mut handle_guard = session.handle.lock().await;
    let handle = handle_guard.as_mut().ok_or_else(|| AppError::msg("会话未连接"))?;
    let channel = handle.channel_open_session().await?;
    // 关键：先请求 sftp 子系统，否则服务器不会启动 SFTP 服务
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| AppError::msg(format!("请求 sftp 子系统失败: {e}")))?;
    let sftp = SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| AppError::msg(format!("SFTP 初始化失败: {e}")))?;
    let arc = Arc::new(sftp);
    *session.sftp.lock().unwrap() = Some(arc.clone());
    Ok(arc)
}

/// 把 russh-sftp 错误翻译成「操作 + 路径 + 可读原因」。
/// 协议状态包的原始消息只有 "Failure" 这类短语，直接透传用户无从判断，
/// 这里按状态码映射为中文，服务器附带不同说明时一并保留。
pub fn sftp_error(op: &str, path: &str, e: russh_sftp::client::error::Error) -> String {
    use russh_sftp::client::error::Error as SftpError;
    use russh_sftp::protocol::StatusCode;
    let reason = match &e {
        SftpError::Status(s) => {
            let base = match s.status_code {
                StatusCode::NoSuchFile => "文件或目录不存在",
                StatusCode::PermissionDenied => "权限不足",
                StatusCode::Failure => "服务器拒绝操作（常见原因：同名条目已存在、权限不足或路径不合法）",
                StatusCode::BadMessage => "协议错误（报文格式不合法）",
                StatusCode::OpUnsupported => "服务器不支持该操作",
                StatusCode::NoConnection => "SFTP 通道无连接",
                StatusCode::ConnectionLost => "SFTP 通道连接已断开",
                StatusCode::Eof => "意外的文件末尾",
                StatusCode::Ok => "服务器返回成功状态但操作未生效",
            };
            // OpenSSH 对 Failure/Permission denied 只回传与码名相同的短语，重复展示没有信息量；
            // 服务器附带了不同说明时才追加
            let msg = s.error_message.trim();
            let code_text = s.status_code.to_string();
            if !msg.is_empty() && !msg.eq_ignore_ascii_case(&code_text) {
                format!("{base}（服务器: {msg}）")
            } else {
                base.to_string()
            }
        }
        SftpError::Timeout => "服务器响应超时".to_string(),
        _ => e.to_string(),
    };
    format!("{op}失败: {path}: {reason}")
}

/* ---------------- 传输引擎 ---------------- */

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferProgress {
    pub tid: u64,
    pub transferred: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDone {
    pub tid: u64,
    pub ok: bool,
    pub error: Option<String>,
}

pub struct TransferState {
    pub total: AtomicU64,
    pub transferred: AtomicU64,
    pub paused: AtomicBool,
    pub cancelled: AtomicBool,
}

pub struct TransferManager {
    pub items: Mutex<HashMap<u64, Arc<TransferState>>>,
    next_id: AtomicU64,
}

impl TransferManager {
    pub fn new() -> Self {
        TransferManager { items: Mutex::new(HashMap::new()), next_id: AtomicU64::new(1) }
    }

    pub fn new_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn get(&self, tid: u64) -> Option<Arc<TransferState>> {
        self.items.lock().unwrap().get(&tid).cloned()
    }

    pub fn remove(&self, tid: u64) {
        self.items.lock().unwrap().remove(&tid);
    }
}

/// 全局后台删除管理器（tauri State）
pub struct Deletes(pub Arc<DeleteManager>);

/// 已完成删除任务的终态记录（delete-done 事件 + 迟到对账共用）
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResult {
    pub rid: u64,
    pub sid: u32,
    pub path: String,
    pub ok: bool,
    pub deleted: u64,
    pub error: Option<String>,
}

/// 后台删除任务状态：删除无法预知总数，只累计已删条目 + 取消标志
pub struct DeleteState {
    pub deleted: AtomicU64,
    pub cancelled: AtomicBool,
    /// 正在删除的路径（进度事件携带，界面可见当前进展）
    pub current: Mutex<String>,
    /// 上次进度事件发送时间（节流，对齐 transfer-progress 的 100ms）
    pub last_emit: Mutex<tokio::time::Instant>,
}

pub struct DeleteManager {
    items: Mutex<HashMap<u64, Arc<DeleteState>>>,
    /// 已完成任务的终态留底：小目录 rm -rf 秒删时，完成事件可能先于前端建行到达
    /// 而被丢弃，前端建行后用 sftp_rm_fetch_done 对账兜底；60s 后清理
    finished: Mutex<HashMap<u64, (DeleteResult, std::time::Instant)>>,
    next_id: AtomicU64,
}

impl DeleteManager {
    pub fn new() -> Self {
        DeleteManager {
            items: Mutex::new(HashMap::new()),
            finished: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn new_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn insert(&self, id: u64, state: Arc<DeleteState>) {
        self.items.lock().unwrap().insert(id, state);
    }

    pub fn get(&self, id: u64) -> Option<Arc<DeleteState>> {
        self.items.lock().unwrap().get(&id).cloned()
    }

    pub fn remove(&self, id: u64) {
        self.items.lock().unwrap().remove(&id);
    }

    /// 记录任务终态（事件照发，留底供对账），顺带清理超过 60s 未被取走的旧记录
    pub fn finish(&self, result: DeleteResult) {
        let mut fin = self.finished.lock().unwrap();
        fin.retain(|_, (_, at)| at.elapsed() < std::time::Duration::from_secs(60));
        fin.insert(result.rid, (result, std::time::Instant::now()));
    }

    /// 取走任务终态（仅一次；正常路径事件先到，这里返回 None 属预期）
    pub fn take_finished(&self, rid: u64) -> Option<DeleteResult> {
        self.finished.lock().unwrap().remove(&rid).map(|(r, _)| r)
    }
}

const CHUNK: usize = 256 * 1024; // 对齐 Tabby 256KB 读块

#[allow(clippy::too_many_arguments)]
pub async fn run_transfer(
    app: AppHandle,
    transfers: Arc<TransferManager>,
    session: Arc<SessionHandle>,
    tid: u64,
    direction: String,
    local_path: String,
    remote_path: String,
    resume: bool,
) {
    let result = transfer_loop(&app, &transfers, &session, tid, &direction, &local_path, &remote_path, resume).await;
    let (ok, error) = match result {
        Ok(()) => (true, None),
        Err(e) => (false, Some(e.to_string())),
    };
    transfers.remove(tid);
    let _ = app.emit("transfer-done", TransferDone { tid, ok, error });
}

async fn transfer_loop(
    app: &AppHandle,
    transfers: &Arc<TransferManager>,
    session: &Arc<SessionHandle>,
    tid: u64,
    direction: &str,
    local_path: &str,
    remote_path: &str,
    resume: bool,
) -> AppResult<()> {
    let state = transfers.get(tid).ok_or_else(|| AppError::NoSuchTransfer(tid))?;
    let sftp = get_sftp(session).await?;

    // 总大小
    let total: u64 = if direction == "upload" {
        tokio::fs::metadata(local_path).await.map(|m| m.len()).unwrap_or(0)
    } else {
        sftp.metadata(remote_path).await.ok().and_then(|m| m.size).unwrap_or(0)
    };
    state.total.store(total, Ordering::Relaxed);

    let mut last_emit = tokio::time::Instant::now();

    macro_rules! progress {
        ($transferred:expr) => {
            state.transferred.store($transferred, Ordering::Relaxed);
            if last_emit.elapsed() >= std::time::Duration::from_millis(100) {
                let _ = app.emit(
                    "transfer-progress",
                    TransferProgress { tid, transferred: $transferred, total },
                );
                last_emit = tokio::time::Instant::now();
            }
        };
    }

    async fn check_flags(state: &Arc<TransferState>) -> AppResult<bool> {
        if state.cancelled.load(Ordering::Relaxed) {
            return Err(AppError::Cancelled);
        }
        while state.paused.load(Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            if state.cancelled.load(Ordering::Relaxed) {
                return Err(AppError::Cancelled);
            }
        }
        Ok(true)
    }

    if direction == "upload" {
        use russh_sftp::protocol::OpenFlags;
        use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
        let mut local = tokio::fs::File::open(local_path).await?;
        // 断点续传：远端已有部分文件（0 < remote < 本地大小）时从该偏移继续
        let mut start_offset: u64 = 0;
        if resume {
            let remote_size = sftp.metadata(remote_path).await.ok().and_then(|m| m.size).unwrap_or(0);
            let local_size = local.metadata().await.map(|m| m.len()).unwrap_or(0);
            if remote_size > 0 && remote_size < local_size {
                start_offset = remote_size;
                local.seek(std::io::SeekFrom::Start(remote_size)).await?;
                crate::logger::log(&format!("tid={tid} 上传续传：从偏移 {remote_size} 继续（本地共 {local_size}）"));
            }
        }
        let flags = if start_offset > 0 {
            // 续传：保留远端已有内容，从末尾追加
            OpenFlags::CREATE | OpenFlags::WRITE
        } else {
            OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE
        };
        let mut remote = sftp.open_with_flags(remote_path, flags).await.map_err(|e| AppError::msg(sftp_error("打开远程文件", remote_path, e)))?;
        if start_offset > 0 {
            remote.seek(std::io::SeekFrom::Start(start_offset)).await.map_err(|e| AppError::msg(format!("远端 seek 失败: {e}")))?;
        }
        state.transferred.store(start_offset, Ordering::Relaxed);
        let mut buf = vec![0u8; CHUNK];
        let mut offset: u64 = start_offset;
        loop {
            check_flags(&state).await?;
            let n = local.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            remote.write_all(&buf[..n]).await?;
            offset += n as u64;
            progress!(offset);
        }
        let _ = remote.shutdown().await;
    } else {
        use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
        let mut remote = sftp.open(remote_path).await.map_err(|e| AppError::msg(sftp_error("打开远程文件", remote_path, e)))?;
        // 断点续传：本地已有部分文件（0 < local < 远端大小）时从该偏移继续
        let mut start_offset: u64 = 0;
        if resume {
            let local_size = tokio::fs::metadata(local_path).await.map(|m| m.len()).unwrap_or(0);
            if local_size > 0 && (total == 0 || local_size < total) {
                start_offset = local_size;
                remote.seek(std::io::SeekFrom::Start(local_size)).await.map_err(|e| AppError::msg(format!("远端 seek 失败: {e}")))?;
                crate::logger::log(&format!("tid={tid} 下载续传：从偏移 {local_size} 继续（远端共 {total}）"));
            }
        }
        let local_file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(start_offset == 0)
            .open(local_path)
            .await?;
        let mut local = tokio::io::BufWriter::new(local_file);
        if start_offset > 0 {
            local.seek(std::io::SeekFrom::Start(start_offset)).await?;
        }
        state.transferred.store(start_offset, Ordering::Relaxed);
        let mut buf = vec![0u8; CHUNK];
        loop {
            check_flags(&state).await?;
            let n = remote.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            local.write_all(&buf[..n]).await?;
            offset_written(&state, n as u64);
            progress_local(&app, tid, state.transferred.load(Ordering::Relaxed), total, &mut last_emit);
        }
        local.flush().await?;
        let _ = remote.shutdown().await;
    }
    let total_now = state.total.load(Ordering::Relaxed);
    let _ = app.emit("transfer-progress", TransferProgress { tid, transferred: total_now, total: total_now });
    Ok(())
}

fn offset_written(state: &Arc<TransferState>, n: u64) {
    state.transferred.fetch_add(n, Ordering::Relaxed);
}

fn progress_local(app: &AppHandle, tid: u64, transferred: u64, total: u64, last_emit: &mut tokio::time::Instant) {
    if last_emit.elapsed() >= std::time::Duration::from_millis(100) {
        let _ = app.emit("transfer-progress", TransferProgress { tid, transferred, total });
        *last_emit = tokio::time::Instant::now();
    }
}

/// 目录批次传输的文件级并发数：单条 SFTP 通道上多文件流水，
/// 摊薄海量小文件的逐个往返开销，又不至于压满通道
const BATCH_CONCURRENCY: usize = 6;

/// 目录传输批次任务：后台展开文件清单 → 建目标端目录树 → 并发池逐文件传输。
/// 队列只呈现一行，进度为聚合字节数；暂停/取消作用于整批；
/// 单个文件失败不中断批次（计数 + 保留首个错误），断点续传按文件偏移继续。
#[allow(clippy::too_many_arguments)]
pub async fn run_batch_transfer(
    app: AppHandle,
    transfers: Arc<TransferManager>,
    session: Arc<SessionHandle>,
    tid: u64,
    direction: String,
    local_root: String,
    remote_root: String,
    resume: bool,
) {
    let result = batch_transfer_loop(&app, &transfers, &session, tid, &direction, &local_root, &remote_root, resume).await;
    let (ok, error) = match &result {
        Ok((0, _)) => (true, None),
        Ok((failed, Some(first))) => (false, Some(format!("{failed} 个文件传输失败，首个错误：{first}"))),
        Ok((failed, None)) => (false, Some(format!("{failed} 个文件传输失败"))),
        Err(e) => (false, Some(e.to_string())),
    };
    transfers.remove(tid);
    let _ = app.emit("transfer-done", TransferDone { tid, ok, error });
}

async fn batch_transfer_loop(
    app: &AppHandle,
    transfers: &Arc<TransferManager>,
    session: &Arc<SessionHandle>,
    tid: u64,
    direction: &str,
    local_root: &str,
    remote_root: &str,
    resume: bool,
) -> AppResult<(u64, Option<String>)> {
    let state = transfers.get(tid).ok_or_else(|| AppError::NoSuchTransfer(tid))?;
    let sftp = get_sftp(session).await?;

    // 1. 展开文件清单（上传走本地遍历，下载走 SFTP 遍历），算出总字节量
    let files = expand_entries(session, direction, local_root, remote_root).await?;
    let total: u64 = files.iter().map(|(_, _, s)| s).sum();
    state.total.store(total, Ordering::Relaxed);
    let _ = app.emit("transfer-progress", TransferProgress { tid, transferred: state.transferred.load(Ordering::Relaxed), total });
    crate::logger::log(&format!("tid={tid} 批次传输展开：{} 个文件，共 {total} 字节", files.len()));

    // 2. 建目标端目录树
    if direction == "upload" {
        ensure_remote_dirs(&sftp, &files).await;
    } else {
        ensure_local_dirs(&files).await;
    }

    // 3. 并发池：工作线程从共享队列拉文件；进度事件由工作项节流上报
    let queue = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from(files)));
    let failed = Arc::new(AtomicU64::new(0));
    let first_err: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let last_emit = Arc::new(std::sync::Mutex::new(tokio::time::Instant::now()));
    let file_count = { queue.lock().unwrap().len() };
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..BATCH_CONCURRENCY.min(file_count) {
        let app2 = app.clone();
        let sftp2 = sftp.clone();
        let state2 = state.clone();
        let queue2 = queue.clone();
        let failed2 = failed.clone();
        let first_err2 = first_err.clone();
        let last_emit2 = last_emit.clone();
        let direction2 = direction.to_string();
        workers.spawn(async move {
            loop {
                let next = { queue2.lock().unwrap().pop_front() };
                let Some((local_path, remote_path, size)) = next else { break };
                match batch_copy_one(&app2, tid, &sftp2, &state2, &direction2, &local_path, &remote_path, resume, size, &last_emit2).await {
                    Ok(()) => {}
                    Err(AppError::Cancelled) => {
                        // 取消：本工作线程收工（其余线程会在下个文件检查时同样退出）
                        break;
                    }
                    Err(e) => {
                        // 单文件失败不中断批次
                        failed2.fetch_add(1, Ordering::Relaxed);
                        let mut fe = first_err2.lock().unwrap();
                        if fe.is_none() {
                            *fe = Some(format!("{local_path}: {e}"));
                        }
                        crate::logger::log(&format!("tid={tid} 批次文件失败 {local_path}: {e}"));
                    }
                }
            }
        });
    }
    while workers.join_next().await.is_some() {}
    let failed = failed.load(Ordering::Relaxed);
    let first = first_err.lock().unwrap().clone();
    Ok((failed, first))
}

/// 批次内单文件拷贝：对齐单文件传输的续传/分块逻辑，
/// 进度改为聚合累加（fetch_add），事件按共享节流器上报
async fn batch_copy_one(
    app: &AppHandle,
    tid: u64,
    sftp: &Arc<SftpSession>,
    state: &Arc<TransferState>,
    direction: &str,
    local_path: &str,
    remote_path: &str,
    resume: bool,
    file_size: u64,
    last_emit: &Arc<std::sync::Mutex<tokio::time::Instant>>,
) -> AppResult<()> {
    async fn check_flags(state: &Arc<TransferState>) -> AppResult<()> {
        if state.cancelled.load(Ordering::Relaxed) {
            return Err(AppError::Cancelled);
        }
        while state.paused.load(Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            if state.cancelled.load(Ordering::Relaxed) {
                return Err(AppError::Cancelled);
            }
        }
        Ok(())
    }

    fn emit(
        app: &AppHandle,
        tid: u64,
        state: &Arc<TransferState>,
        last_emit: &Arc<std::sync::Mutex<tokio::time::Instant>>,
    ) {
        let mut le = last_emit.lock().unwrap();
        if le.elapsed() >= std::time::Duration::from_millis(100) {
            let t = state.transferred.load(Ordering::Relaxed);
            let total = state.total.load(Ordering::Relaxed);
            let _ = app.emit("transfer-progress", TransferProgress { tid, transferred: t, total });
            *le = tokio::time::Instant::now();
        }
    }

    if direction == "upload" {
        use russh_sftp::protocol::OpenFlags;
        use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
        let mut local = tokio::fs::File::open(local_path).await?;
        let mut start_offset: u64 = 0;
        if resume {
            let remote_size = sftp.metadata(remote_path).await.ok().and_then(|m| m.size).unwrap_or(0);
            let local_size = local.metadata().await.map(|m| m.len()).unwrap_or(0);
            if remote_size > 0 && remote_size < local_size {
                start_offset = remote_size;
                local.seek(std::io::SeekFrom::Start(remote_size)).await?;
            }
        }
        let flags = if start_offset > 0 {
            OpenFlags::CREATE | OpenFlags::WRITE
        } else {
            OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE
        };
        let mut remote = sftp.open_with_flags(remote_path, flags).await.map_err(|e| AppError::msg(sftp_error("打开远程文件", remote_path, e)))?;
        if start_offset > 0 {
            remote.seek(std::io::SeekFrom::Start(start_offset)).await.map_err(|e| AppError::msg(format!("远端 seek 失败: {e}")))?;
            state.transferred.fetch_add(start_offset, Ordering::Relaxed);
        }
        let mut buf = vec![0u8; CHUNK];
        loop {
            check_flags(state).await?;
            let n = local.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            remote.write_all(&buf[..n]).await?;
            state.transferred.fetch_add(n as u64, Ordering::Relaxed);
            emit(app, tid, state, last_emit);
        }
        let _ = remote.shutdown().await;
    } else {
        use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
        let mut remote = sftp.open(remote_path).await.map_err(|e| AppError::msg(sftp_error("打开远程文件", remote_path, e)))?;
        let mut start_offset: u64 = 0;
        if resume {
            let local_size = tokio::fs::metadata(local_path).await.map(|m| m.len()).unwrap_or(0);
            if local_size > 0 && (file_size == 0 || local_size < file_size) {
                start_offset = local_size;
                remote.seek(std::io::SeekFrom::Start(local_size)).await.map_err(|e| AppError::msg(format!("远端 seek 失败: {e}")))?;
                state.transferred.fetch_add(start_offset, Ordering::Relaxed);
            }
        }
        let local_file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(start_offset == 0)
            .open(local_path)
            .await?;
        let mut local = tokio::io::BufWriter::new(local_file);
        if start_offset > 0 {
            local.seek(std::io::SeekFrom::Start(start_offset)).await?;
        }
        let mut buf = vec![0u8; CHUNK];
        loop {
            check_flags(state).await?;
            let n = remote.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            local.write_all(&buf[..n]).await?;
            state.transferred.fetch_add(n as u64, Ordering::Relaxed);
            emit(app, tid, state, last_emit);
        }
        local.flush().await?;
        let _ = remote.shutdown().await;
    }
    Ok(())
}

/// 上传批次：按文件清单的父目录逐级创建远程目录（已存在则跳过）
async fn ensure_remote_dirs(sftp: &Arc<SftpSession>, files: &[(String, String, u64)]) {
    let mut dirs: Vec<String> = files
        .iter()
        .map(|(_, r, _)| {
            std::path::Path::new(r)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .collect();
    dirs.sort();
    dirs.dedup();
    for d in dirs {
        let mut partial = String::new();
        for seg in d.split('/').filter(|s| !s.is_empty()) {
            partial = format!("{}/{}", partial.trim_end_matches('/'), seg);
            if sftp.metadata(&partial).await.is_err() {
                let _ = sftp.create_dir(&partial).await;
            }
        }
    }
}

/// 下载批次：按文件清单的父目录创建本地目录
async fn ensure_local_dirs(files: &[(String, String, u64)]) {
    let mut dirs: Vec<String> = files
        .iter()
        .map(|(l, _, _)| {
            std::path::Path::new(l)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .collect();
    dirs.sort();
    dirs.dedup();
    for d in dirs {
        let _ = tokio::fs::create_dir_all(&d).await;
    }
}

/// 递归展开目录：上传（本地遍历）/ 下载（SFTP 遍历）
pub async fn expand_entries(
    session: &Arc<SessionHandle>,
    direction: &str,
    local_path: &str,
    remote_path: &str,
) -> AppResult<Vec<(String, String, u64)>> {
    let mut out = Vec::new();
    if direction == "upload" {
        let meta = tokio::fs::metadata(local_path).await?;
        if meta.is_dir() {
            let mut stack = vec![local_path.to_string()];
            while let Some(dir) = stack.pop() {
                let mut rd = tokio::fs::read_dir(&dir).await?;
                while let Some(entry) = rd.next_entry().await? {
                    let p = entry.path().to_string_lossy().to_string();
                    if entry.file_type().await?.is_dir() {
                        stack.push(p);
                    } else {
                        // 对去掉尾分隔符的源路径截取相对路径，保证 rel 以 / 开头
                        //（源路径带尾分隔符时 strip_prefix 会丢掉它，拼到目标端变成名字粘连）
                        let rel = p
                            .strip_prefix(local_path.trim_end_matches(std::path::MAIN_SEPARATOR))
                            .unwrap_or("")
                            .replace('\\', "/");
                        let remote_child = format!("{}{}", remote_path.trim_end_matches('/'), rel);
                        let size = entry.metadata().await.map(|m| m.len()).unwrap_or(0);
                        out.push((p, remote_child, size));
                    }
                }
            }
        } else {
            out.push((local_path.to_string(), remote_path.to_string(), meta.len()));
        }
    } else {
        let sftp = get_sftp(session).await?;
        let meta = sftp.metadata(remote_path).await.ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        if is_dir {
            let mut stack = vec![remote_path.to_string()];
            while let Some(dir) = stack.pop() {
                let entries = sftp.read_dir(&dir).await.map_err(|e| AppError::msg(sftp_error("读取目录", &dir, e)))?;
                for e in entries {
                    let name = e.file_name();
                    if name == "." || name == ".." {
                        continue;
                    }
                    let child = format!("{}/{}", dir.trim_end_matches('/'), name);
                    let is_child_dir = e.metadata().is_dir();
                    if is_child_dir {
                        stack.push(child);
                    } else {
                        let size = e.metadata().size.unwrap_or(0);
                        // 对去掉尾分隔符的远程基路径截取，rel 恒以 / 开头，本地按平台分隔符拼接
                        let rel = child.strip_prefix(remote_path.trim_end_matches('/')).unwrap_or("");
                        let local_child = format!(
                            "{}{}",
                            local_path.trim_end_matches(std::path::MAIN_SEPARATOR),
                            rel.replace('/', std::path::MAIN_SEPARATOR_STR)
                        );
                        out.push((local_child, child, size));
                    }
                }
            }
        } else {
            let size = meta.and_then(|m| m.size).unwrap_or(0);
            out.push((local_path.to_string(), remote_path.to_string(), size));
        }
    }
    Ok(out)
}
