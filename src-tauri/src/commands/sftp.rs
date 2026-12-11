use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use tauri::{AppHandle, Emitter};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::error::AppError;
use crate::ssh::{self, DeleteResult, DeleteState, Deletes, Sessions};
use russh_sftp::client::fs::DirEntry;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteEntry {
    pub name: String,
    pub kind: String,
    pub size: u64,
    pub mtime: u64,
    pub attrs: String,
}

fn attrs_string(permissions: Option<u32>) -> String {
    let Some(p) = permissions else { return String::new() };
    let file_type = match p & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        _ => '-',
    };
    let mut s = String::with_capacity(10);
    s.push(file_type);
    for shift in [6u32, 3, 0] {
        let bits = (p >> shift) & 0o7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

fn map_entry(e: &DirEntry) -> RemoteEntry {
    let meta = e.metadata();
    let kind = if meta.is_dir() { "dir" } else { "file" };
    RemoteEntry {
        name: e.file_name(),
        kind: kind.into(),
        size: meta.size.unwrap_or(0),
        mtime: meta.mtime.map(|t| (t as u64) * 1000).unwrap_or(0),
        attrs: attrs_string(meta.permissions),
    }
}

/// 列出远程目录
#[tauri::command]
pub async fn sftp_list(sessions: tauri::State<'_, Sessions>, sid: u32, path: String) -> Result<Vec<RemoteEntry>, String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    let entries = sftp.read_dir(&path).await.map_err(|e| ssh::sftp_error("读取目录", &path, e))?;
    Ok(entries.into_iter().map(|e| map_entry(&e)).collect())
}

/// 解析登录用户主目录（SFTP realpath "."）：文件栏初始目录用它，不再硬编码 /root
#[tauri::command]
pub async fn sftp_home(sessions: tauri::State<'_, Sessions>, sid: u32) -> Result<String, String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    sftp.canonicalize(".").await.map_err(|e| ssh::sftp_error("解析主目录", ".", e))
}

#[tauri::command]
pub async fn sftp_mkdir(sessions: tauri::State<'_, Sessions>, sid: u32, path: String) -> Result<(), String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    // 预检同名：SFTP 对已存在条目返回的是通用 Failure，无法区分原因，这里直接给出准确提示
    if sftp.metadata(&path).await.is_ok() {
        return Err(format!("创建文件夹失败: {path}: 已存在同名文件或文件夹"));
    }
    sftp.create_dir(&path).await.map_err(|e| ssh::sftp_error("创建文件夹", &path, e))
}

/* ---------- 删除：并发递归 + 服务器端 rm -rf 快速通道 + 后台任务进度 ---------- */

/// 并发删除的在途 SFTP 请求数上限：SFTP 单 channel 按 request id 复用，
/// 少量并发即可摊平大目录删除的往返等待，又不至于压满服务器 sftp-server 队列
const RM_CONCURRENCY: usize = 8;
/// 进度事件节流间隔（对齐 transfer-progress）
const RM_PROGRESS_INTERVAL_MS: u64 = 100;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RmStarted {
    pub rid: u64,
    /// shell = 服务器端 rm -rf 快速通道；sftp = 并发 SFTP 删除
    pub mode: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RmProgress {
    pub rid: u64,
    pub deleted: u64,
    pub current: String,
}

/// 防御：拒绝删除文件系统根目录（rm -rf 快速通道放大了误删的破坏面，双入口统一拦截）
fn ensure_not_root(path: &str) -> Result<(), String> {
    if path.trim_end_matches('/').is_empty() {
        return Err("不能删除根目录 /".into());
    }
    Ok(())
}

/// 启动后台删除：立即返回任务 id，删除在后台执行，
/// 进度经 delete-progress / delete-done 事件推送，界面全程不被阻塞。
/// 目录优先走服务器端 `rm -rf`（一次往返，秒级；设置页「快速删除」关闭则跳过），
/// shell 不可用（受限账号/非 POSIX 服务器）自动回退并发 SFTP 删除。
#[tauri::command]
pub async fn sftp_rm_start(
    app: AppHandle,
    deletes: tauri::State<'_, Deletes>,
    sessions: tauri::State<'_, Sessions>,
    sid: u32,
    path: String,
    // 设置页「快速删除」开关：false 时目录不做 rm -rf 尝试，直接并发 SFTP 删除
    // Option = 前端可不传（Tauri 对 Option 参数自动可省略），缺省保持快速通道行为
    use_shell_rm: Option<bool>,
) -> Result<RmStarted, String> {
    let use_shell_rm = use_shell_rm.unwrap_or(true);
    ensure_not_root(&path)?;
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    let is_dir = sftp
        .metadata(&path)
        .await
        .map(|m| m.is_dir())
        .map_err(|e| ssh::sftp_error("删除", &path, e))?;

    let rid = deletes.0.new_id();
    let state = Arc::new(DeleteState {
        deleted: AtomicU64::new(0),
        cancelled: AtomicBool::new(false),
        current: std::sync::Mutex::new(path.clone()),
        last_emit: std::sync::Mutex::new(tokio::time::Instant::now()),
    });
    deletes.0.insert(rid, state.clone());

    let mode = if is_dir && use_shell_rm { "shell" } else { "sftp" };
    let app2 = app.clone();
    let deletes2 = deletes.0.clone();
    let path2 = path.clone();
    tauri::async_runtime::spawn(async move {
        let result = run_rm_task(&app2, &session, &sftp, rid, &state, path2.clone(), is_dir, use_shell_rm).await;
        let deleted = state.deleted.load(Ordering::Relaxed);
        let (ok, error) = match &result {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e.clone())),
        };
        deletes2.remove(rid);
        // 先留底再发事件：事件可能先于前端建行到达（小目录 rm -rf 秒删）而被丢弃，
        // 前端建行后经 sftp_rm_fetch_done 对账兜底
        let done = DeleteResult { rid, sid, path: path2, ok, deleted, error };
        crate::logger::log(&format!("后台删除完成 rid={} ok={} deleted={} err={:?}", done.rid, done.ok, done.deleted, done.error));
        deletes2.finish(done.clone());
        let _ = app2.emit("delete-done", done);
    });
    Ok(RmStarted { rid, mode: mode.into() })
}

/// 拉取已完成的删除任务终态（一次性）：正常路径完成事件先到，这里返回 None 属预期；
/// 仅用于建行晚于任务完成（事件被丢弃）时的对账
#[tauri::command]
pub async fn sftp_rm_fetch_done(
    deletes: tauri::State<'_, Deletes>,
    rid: u64,
) -> Result<Option<DeleteResult>, String> {
    Ok(deletes.0.take_finished(rid))
}

/// 取消后台删除任务：停止派发新的删除请求，在途请求执行完后收尾
#[tauri::command]
pub async fn sftp_rm_cancel(deletes: tauri::State<'_, Deletes>, rid: u64) -> Result<(), String> {
    if let Some(state) = deletes.0.get(rid) {
        state.cancelled.store(true, Ordering::Relaxed);
        Ok(())
    } else {
        Err("任务不存在".into())
    }
}

/// 删除文件/目录（同步语义，供 MCP 等潜在调用方使用）：目录递归并发删除
#[tauri::command]
pub async fn sftp_rm(
    app: AppHandle,
    sessions: tauri::State<'_, Sessions>,
    sid: u32,
    path: String,
) -> Result<(), String> {
    ensure_not_root(&path)?;
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    let is_dir = sftp
        .metadata(&path)
        .await
        .map(|m| m.is_dir())
        .map_err(|e| ssh::sftp_error("删除", &path, e))?;
    let state = Arc::new(DeleteState {
        deleted: AtomicU64::new(0),
        cancelled: AtomicBool::new(false),
        current: std::sync::Mutex::new(path.clone()),
        last_emit: std::sync::Mutex::new(tokio::time::Instant::now()),
    });
    run_rm_task(&app, &session, &sftp, 0, &state, path, is_dir, true).await
}

/// 删除任务的公共入口：目录先试 rm -rf 快速通道（use_shell_rm 开启时），失败或文件走并发 SFTP 删除
async fn run_rm_task(
    app: &AppHandle,
    session: &Arc<crate::ssh::SessionHandle>,
    sftp: &Arc<russh_sftp::client::SftpSession>,
    rid: u64,
    state: &Arc<DeleteState>,
    path: String,
    is_dir: bool,
    use_shell_rm: bool,
) -> Result<(), String> {
    let sem = Arc::new(Semaphore::new(RM_CONCURRENCY));
    if !is_dir {
        // 单文件：单次请求直接删
        sftp.remove_file(&path).await.map_err(|e| ssh::sftp_error("删除", &path, e))?;
        state.deleted.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    }
    let _ = app.emit(
        "delete-progress",
        RmProgress { rid, deleted: state.deleted.load(Ordering::Relaxed), current: path.clone() },
    );
    // 快速通道：rm 成功且路径确实消失才算完成；仍在（个别服务器吞错误码）则回退 SFTP；
    // 「快速删除」开关关闭时跳过 rm 尝试，静默直接并发 SFTP 删除（终态日志已足够）
    if use_shell_rm {
        if shell_rm_rf(session, &path).await {
            if sftp.metadata(&path).await.is_err() {
                crate::logger::log(&format!("后台删除快速通道完成 path={path}"));
                return Ok(());
            }
            crate::logger::log(&format!("后台删除快速通道后路径仍存在，回退并发 SFTP path={path}"));
        } else {
            crate::logger::log(&format!("后台删除快速通道不可用，回退并发 SFTP path={path}"));
        }
    }
    rm_tree(app, sftp, state, rid, path, &sem).await
}

/// 服务器端快速删除：exec `rm -rf -- '<path>'`（无 PTY，无别名/环境干扰）。
/// 只有「命令执行成功且退出码为 0」才返回 true；通道被禁、非 POSIX 服务器、
/// 权限不足等一律返回 false，由调用方回退并发 SFTP 删除。
async fn shell_rm_rf(session: &Arc<crate::ssh::SessionHandle>, path: &str) -> bool {
    // 单引号包裹 + '\'' 拼接转义：覆盖路径中的单引号等任意字符
    let escaped = path.replace('\'', "'\\''");
    let cmd = format!("rm -rf -- '{}'", escaped);
    let mut channel = {
        let mut guard = session.handle.lock().await;
        let Some(handle) = guard.as_mut() else { return false };
        let Ok(ch) = handle.channel_open_session().await else { return false };
        if ch.exec(true, cmd).await.is_err() {
            return false;
        }
        // 立即关闭我方 stdin：rm 不读标准输入不受影响；SFTP-only 账号
        // （ForceCommand internal-sftp）的 exec 通道上跑的是 sftp-server，
        // 不关 stdin 它会一直等协议包、EOF/ExitStatus 永不到达，本循环永久阻塞
        let _ = ch.eof().await;
        ch
    };
    let mut exit_code: Option<u32> = None;
    // 大目录的 rm 会在服务器端跑很久，等它自然结束（会话断开时 wait 返回 None 兜底）；
    // OpenSSH 消息顺序为 EOF → exit-status → close：EOF 后须继续等退出码，
    // 拿到退出码后最多再等 5s（个别服务器不发 close，拿到结果即可判定成败）。
    // 注意：select! 的禁用分支（if 守卫为 false）仍会求值 async 表达式本身，
    // unwrap 必须包进 async 块推迟到轮询时执行（对齐 mcp/tools.rs exec 的惯用法），
    // 否则首轮循环 eof_grace/exit_grace 尚为 None 时直接 panic、任务静默死亡
    let mut eof_grace: Option<tokio::time::Instant> = None;
    let mut exit_grace: Option<tokio::time::Instant> = None;
    loop {
        let msg = tokio::select! {
            m = channel.wait() => m,
            _ = async { tokio::time::sleep_until(eof_grace.unwrap()).await }, if eof_grace.is_some() => break,
            _ = async { tokio::time::sleep_until(exit_grace.unwrap()).await }, if exit_grace.is_some() => break,
        };
        match msg {
            Some(russh::ChannelMsg::ExitStatus { exit_status }) => {
                exit_code = Some(exit_status);
                if exit_grace.is_none() {
                    exit_grace = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(5));
                }
            }
            Some(russh::ChannelMsg::Eof) => {
                if eof_grace.is_none() {
                    eof_grace = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(1500));
                }
            }
            Some(russh::ChannelMsg::Close) | None => break,
            _ => {}
        }
    }
    crate::logger::log(&format!("后台删除 rm -rf 退出码={exit_code:?} path={path}"));
    exit_code == Some(0)
}

/// 并发递归删除：目录内文件并发删除（信号量限流在途请求数），子目录并发递归。
/// 单项失败不中断其余条目（对齐 rm -rf 语义，尽量多删），结束时返回首个错误；
/// 所有子项完成后才删除目录本身。
/// 递归 async fn 无法让编译器推断 Send（未来类型自引用），按惯例装箱并显式标注 Send。
fn rm_tree<'a>(
    app: &'a AppHandle,
    sftp: &'a Arc<russh_sftp::client::SftpSession>,
    state: &'a Arc<DeleteState>,
    rid: u64,
    dir: String,
    sem: &'a Arc<Semaphore>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
    Box::pin(rm_tree_impl(app, sftp, state, rid, dir, sem))
}

async fn rm_tree_impl(
    app: &AppHandle,
    sftp: &Arc<russh_sftp::client::SftpSession>,
    state: &Arc<DeleteState>,
    rid: u64,
    dir: String,
    sem: &Arc<Semaphore>,
) -> Result<(), String> {
    if state.cancelled.load(Ordering::Relaxed) {
        return Err("已取消".into());
    }
    let entries = {
        let _permit = sem.acquire().await;
        sftp.read_dir(&dir).await.map_err(|e| ssh::sftp_error("删除", &dir, e))?
    };
    let mut files = JoinSet::new();
    let mut subdirs = Vec::new();
    for e in entries {
        let name = e.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let child = format!("{}/{}", dir.trim_end_matches('/'), name);
        if e.metadata().is_dir() {
            subdirs.push(child);
        } else {
            *state.current.lock().unwrap() = child.clone();
            let sftp2 = sftp.clone();
            let sem2 = sem.clone();
            let state2 = state.clone();
            files.spawn(async move {
                let _permit = sem2.acquire().await;
                // 已取消则跳过派发队列中尚未开始的删除：在途请求执行完即止，不再新增删除动作
                if state2.cancelled.load(Ordering::Relaxed) {
                    return (Ok(()), child, true);
                }
                let r = sftp2.remove_file(&child).await.map_err(|e| ssh::sftp_error("删除", &child, e));
                (r, child, false)
            });
        }
    }
    let mut first_err: Option<String> = None;
    while let Some(joined) = files.join_next().await {
        let (r, _child, skipped) = joined.unwrap_or_else(|je| {
            (Err(format!("删除任务异常: {je}")), String::new(), false)
        });
        if skipped {
            continue;
        }
        match r {
            Ok(()) => {
                state.deleted.fetch_add(1, Ordering::Relaxed);
                emit_rm_progress(app, rid, state);
            }
            Err(e) => {
                crate::logger::log(&format!("后台删除失败: {e}"));
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    // 子目录并发递归（克隆移入 async block，满足 JoinSet::spawn 的 'static 约束）
    let mut subs = JoinSet::new();
    for d in subdirs {
        let app2 = app.clone();
        let sftp2 = sftp.clone();
        let state2 = state.clone();
        let sem2 = sem.clone();
        subs.spawn(async move { rm_tree(&app2, &sftp2, &state2, rid, d, &sem2).await });
    }    while let Some(joined) = subs.join_next().await {
        if let Ok(Err(e)) = joined {
            crate::logger::log(&format!("后台删除失败: {e}"));
            if first_err.is_none() {
                first_err = Some(e);
            }
        }
    }
    if let Some(e) = first_err {
        return Err(e);
    }
    if state.cancelled.load(Ordering::Relaxed) {
        return Err("已取消".into());
    }
    *state.current.lock().unwrap() = dir.clone();
    {
        let _permit = sem.acquire().await;
        sftp.remove_dir(&dir).await.map_err(|e| ssh::sftp_error("删除", &dir, e))?;
    }
    state.deleted.fetch_add(1, Ordering::Relaxed);
    emit_rm_progress(app, rid, state);
    Ok(())
}

/// 节流推送删除进度（100ms 一条，避免事件风暴）
fn emit_rm_progress(app: &AppHandle, rid: u64, state: &Arc<DeleteState>) {
    let mut last = state.last_emit.lock().unwrap();
    if last.elapsed() < std::time::Duration::from_millis(RM_PROGRESS_INTERVAL_MS) {
        return;
    }
    *last = tokio::time::Instant::now();
    let _ = app.emit(
        "delete-progress",
        RmProgress {
            rid,
            deleted: state.deleted.load(Ordering::Relaxed),
            current: state.current.lock().unwrap().clone(),
        },
    );
}

#[tauri::command]
pub async fn sftp_rename(
    sessions: tauri::State<'_, Sessions>,
    sid: u32,
    path: String,
    new_path: String,
) -> Result<(), String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    // 预检目标已存在：SFTP rename 不覆盖同名条目，返回的通用 Failure 无法区分原因
    // （仅大小写变更时目标即源自身，跳过预检，避免在大小写不敏感的服务器上误报）
    if !new_path.eq_ignore_ascii_case(&path) && sftp.metadata(&new_path).await.is_ok() {
        return Err(format!("重命名失败: {new_path}: 目标路径已存在"));
    }
    sftp.rename(&path, &new_path).await.map_err(|e| ssh::sftp_error("重命名", &path, e))
}

#[tauri::command]
pub async fn sftp_stat(
    sessions: tauri::State<'_, Sessions>,
    sid: u32,
    path: String,
) -> Result<Option<RemoteEntry>, String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    Ok(sftp.metadata(&path).await.ok().map(|m| RemoteEntry {
        name: path.split('/').last().unwrap_or("").to_string(),
        kind: if m.is_dir() { "dir".into() } else { "file".into() },
        size: m.size.unwrap_or(0),
        mtime: m.mtime.map(|t| (t as u64) * 1000).unwrap_or(0),
        attrs: attrs_string(m.permissions),
    }))
}

/// 远程路径是否存在 + 类型（供下载目录创建使用）
#[tauri::command]
pub async fn sftp_exists(sessions: tauri::State<'_, Sessions>, sid: u32, path: String) -> Result<bool, String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    Ok(sftp.metadata(&path).await.is_ok())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MkdirsRequest {
    pub sid: u32,
    pub paths: Vec<String>,
}

/// 批量创建远程目录（递归上传文件夹前调用）
#[tauri::command]
pub async fn sftp_mkdirs(sessions: tauri::State<'_, Sessions>, sid: u32, paths: Vec<String>) -> Result<(), String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    for p in paths {
        if sftp.metadata(&p).await.is_ok() {
            continue;
        }
        // 逐级创建
        let mut partial = String::new();
        for seg in p.split('/').filter(|s| !s.is_empty()) {
            partial = format!("{}/{}", partial.trim_end_matches('/'), seg);
            if sftp.metadata(&partial).await.is_err() {
                sftp.create_dir(&partial).await.map_err(|e| ssh::sftp_error("创建目录", &partial, e))?;
            }
        }
    }
    Ok(())
}

/// 更改远程文件/目录权限（八进制，如 644；目录可递归）
#[tauri::command]
pub async fn sftp_chmod(
    sessions: tauri::State<'_, Sessions>,
    sid: u32,
    path: String,
    mode: u32,
    recursive: bool,
) -> Result<u32, String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    if mode > 0o7777 {
        return Err("权限值无效（应为 0-7777 八进制）".into());
    }
    let count = chmod_recursive(sftp.clone(), path.clone(), mode, recursive)
        .await
        .map_err(|e| e.to_string())?;
    Ok(count)
}

fn chmod_recursive(
    sftp: std::sync::Arc<russh_sftp::client::SftpSession>,
    path: String,
    mode: u32,
    recursive: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u32, String>> + Send>> {
    Box::pin(chmod_recursive_impl(sftp, path, mode, recursive))
}

async fn chmod_recursive_impl(
    sftp: std::sync::Arc<russh_sftp::client::SftpSession>,
    path: String,
    mode: u32,
    recursive: bool,
) -> Result<u32, String> {
    // SFTP SETSTAT 的 permissions 携带完整 st_mode：保留原类型位，仅替换权限位
    let meta = sftp.metadata(&path).await.map_err(|e| ssh::sftp_error("读取属性", &path, e))?;
    let type_bits = meta.permissions.unwrap_or(0o100000) & 0o170000;
    let attrs = russh_sftp::protocol::FileAttributes {
        permissions: Some(type_bits | (mode & 0o7777)),
        ..Default::default()
    };
    sftp.set_metadata(&path, attrs)
        .await
        .map_err(|e| ssh::sftp_error("更改权限", &path, e))?;
    let mut count = 1u32;
    if recursive && meta.is_dir() {
        let entries = sftp.read_dir(&path).await.map_err(|e| ssh::sftp_error("读取目录", &path, e))?;
        for e in entries {
            let name = e.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let child = format!("{}/{}", path.trim_end_matches('/'), name);
            count += chmod_recursive(sftp.clone(), child, mode, true).await?;
        }
    }
    Ok(count)
}

/// 上传/下载前确保本地父目录存在（下载递归时使用）
#[tauri::command]
pub async fn local_mkdirs(paths: Vec<String>) -> Result<(), String> {
    for p in paths {
        tokio::fs::create_dir_all(&p)
            .await
            .map_err(|e| AppError::msg(format!("创建目录 {p} 失败: {e}")))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/* ---------- 在线文本编辑（读/写远程文件内容） ---------- */

/// 在线编辑的文件大小上限：10 MB
const EDIT_MAX_SIZE: u64 = 10 * 1024 * 1024;
/// 写回时的字节上限（编辑中粘贴可能使内容增长，放宽到 20 MB）
const EDIT_WRITE_MAX: usize = 20 * 1024 * 1024;

/// 远程文本文件内容（已解码为 UTF-8 文本，行尾统一为 \n）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFileContent {
    pub text: String,
    /// 检测到的编码名（WHATWG 标准名，如 UTF-8 / GBK / Shift_JIS）
    pub encoding: String,
    /// 原文件是否带 BOM
    pub bom: bool,
    /// 原文件行尾是否为 CRLF（保存时按此还原）
    pub crlf: bool,
    /// 解码时是否出现无法映射的字节（以替换符占位，保存将丢失原字节）
    pub lossy: bool,
    /// 原始字节数
    pub size: u64,
}

/// 三级识别并解码：BOM → 严格 UTF-8 → chardetng 特征探测。
/// 返回 (原始解码文本, 编码名, 是否带 BOM, 是否有不可映射字节)。
fn detect_and_decode(bytes: &[u8]) -> (String, String, bool, bool) {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let (text, _, had_errors) = encoding_rs::UTF_8.decode(&bytes[3..]);
        return (text.into_owned(), "UTF-8".into(), true, had_errors);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (text, _, had_errors) = encoding_rs::UTF_16LE.decode(bytes);
        return (text.into_owned(), "UTF-16LE".into(), true, had_errors);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (text, _, had_errors) = encoding_rs::UTF_16BE.decode(bytes);
        return (text.into_owned(), "UTF-16BE".into(), true, had_errors);
    }
    // 无 BOM 的 UTF-16：NUL 占比高时按 16 位解码。
    // 必须放在严格 UTF-8 检查之前——NUL 是合法 UTF-8 字节，否则会被误判为带 NUL 的 UTF-8
    let zeros = bytes.iter().filter(|&&b| b == 0).count();
    if zeros * 8 > bytes.len() {
        let enc = if bytes[0] == 0 { encoding_rs::UTF_16BE } else { encoding_rs::UTF_16LE };
        let (text, _, had_errors) = enc.decode(bytes);
        return (text.into_owned(), enc.name().to_string(), false, had_errors);
    }
    // 合法 UTF-8（含纯 ASCII）直接采用，避免特征探测误判
    if std::str::from_utf8(bytes).is_ok() {
        return (String::from_utf8_lossy(bytes).into_owned(), "UTF-8".into(), false, false);
    }
    let mut det = chardetng::EncodingDetector::new();
    det.feed(bytes, true);
    let enc = det.guess(None, true);
    let (text, _, had_errors) = enc.decode(bytes);
    (text.into_owned(), enc.name().to_string(), false, had_errors)
}

/// 文本按指定编码编码（CRLF 按需还原行尾；UTF-8/UTF-16 按需补 BOM）
fn encode_content(text: &str, encoding: &str, bom: bool, crlf: bool) -> Result<Vec<u8>, String> {
    let normalized = if crlf {
        text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
    } else {
        text.replace("\r\n", "\n")
    };
    let Some(enc) = encoding_rs::Encoding::for_label(encoding.as_bytes()) else {
        return Err(format!("未知编码: {encoding}"));
    };
    // encoding_rs 的 encode() 对 UTF-16 目标会回退输出 UTF-8（见其文档第二返回值），
    // 这里手动打包 UTF-16 码元，避免把 UTF-16 文件写坏
    let utf16le = if std::ptr::eq(enc, encoding_rs::UTF_16LE) {
        Some(true)
    } else if std::ptr::eq(enc, encoding_rs::UTF_16BE) {
        Some(false)
    } else {
        None
    };
    let mut out: Vec<u8> = if let Some(le) = utf16le {
        let mut v = Vec::with_capacity(normalized.len() * 2);
        for unit in normalized.encode_utf16() {
            let bytes = if le { unit.to_le_bytes() } else { unit.to_be_bytes() };
            v.extend_from_slice(&bytes);
        }
        v
    } else {
        let (data, actual, _) = enc.encode(&normalized);
        if !std::ptr::eq(actual, enc) {
            return Err(format!("编码 {encoding} 不支持写回，已放弃保存"));
        }
        data.into_owned()
    };
    // encoding_rs 的 encode 不写 BOM：按原文件的 BOM 标记补回
    if bom {
        let prefix: &[u8] = if std::ptr::eq(enc, encoding_rs::UTF_8) {
            &[0xEF, 0xBB, 0xBF]
        } else if std::ptr::eq(enc, encoding_rs::UTF_16LE) {
            &[0xFF, 0xFE]
        } else if std::ptr::eq(enc, encoding_rs::UTF_16BE) {
            &[0xFE, 0xFF]
        } else {
            &[]
        };
        if !prefix.is_empty() {
            let mut with_bom = Vec::with_capacity(out.len() + prefix.len());
            with_bom.extend_from_slice(prefix);
            with_bom.append(&mut out);
            out = with_bom;
        }
    }
    Ok(out)
}

/// 读取远程文本文件内容（在线编辑用），自动识别编码/换行符
#[tauri::command]
pub async fn sftp_read_file(
    sessions: tauri::State<'_, Sessions>,
    sid: u32,
    path: String,
) -> Result<RemoteFileContent, String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    let meta = sftp.metadata(&path).await.map_err(|e| ssh::sftp_error("读取文件", &path, e))?;
    if meta.is_dir() {
        return Err("无法编辑文件夹".into());
    }
    let size = meta.size.unwrap_or(0);
    if size > EDIT_MAX_SIZE {
        return Err(format!("文件过大（约 {} MB），不支持在线编辑（上限 10 MB）", size / 1024 / 1024));
    }
    use tokio::io::AsyncReadExt;
    let mut file = sftp.open(&path).await.map_err(|e| ssh::sftp_error("打开远程文件", &path, e))?;
    let mut bytes: Vec<u8> = Vec::with_capacity(size.min(EDIT_MAX_SIZE) as usize + 1);
    // take() 防御属性谎报/文件在读取期间被追加，避免内存失控
    (&mut file).take(EDIT_MAX_SIZE + 1).read_to_end(&mut bytes).await
        .map_err(|e| format!("读取远程文件失败: {e}"))?;
    if bytes.len() as u64 > EDIT_MAX_SIZE {
        return Err("文件过大，不支持在线编辑（上限 10 MB）".into());
    }
    let (raw_text, encoding, bom, lossy) = detect_and_decode(&bytes);
    let crlf = raw_text.contains("\r\n");
    let text = if crlf { raw_text.replace("\r\n", "\n").replace('\r', "\n") } else { raw_text };
    Ok(RemoteFileContent { text, encoding, bom, crlf, lossy, size })
}

/// 保存远程文本文件（按读取时识别的编码/换行/BOM 写回），返回写入字节数
#[tauri::command]
pub async fn sftp_write_file(
    sessions: tauri::State<'_, Sessions>,
    sid: u32,
    path: String,
    content: String,
    encoding: String,
    bom: bool,
    crlf: bool,
) -> Result<u64, String> {
    let Some(session) = sessions.0.get(sid) else { return Err("会话不存在".into()) };
    let bytes = encode_content(&content, &encoding, bom, crlf)?;
    if bytes.len() > EDIT_WRITE_MAX {
        return Err("内容过大，保存失败（上限 20 MB）".into());
    }
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;
    use russh_sftp::protocol::OpenFlags;
    use tokio::io::AsyncWriteExt;
    let mut remote = sftp
        .open_with_flags(&path, OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE)
        .await
        .map_err(|e| ssh::sftp_error("保存远程文件", &path, e))?;
    remote.write_all(&bytes).await.map_err(|e| format!("写入远程文件失败: {e}"))?;
    let _ = remote.shutdown().await;
    Ok(bytes.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_plain_utf8() {
        let (text, enc, bom, lossy) = detect_and_decode("hello 世界".as_bytes());
        assert_eq!(text, "hello 世界");
        assert_eq!(enc, "UTF-8");
        assert!(!bom && !lossy);
    }

    #[test]
    fn detect_utf8_bom() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("# 注释".as_bytes());
        let (text, enc, bom, _) = detect_and_decode(&bytes);
        assert_eq!(text, "# 注释");
        assert_eq!(enc, "UTF-8");
        assert!(bom);
    }

    #[test]
    fn detect_utf16le_bom() {
        // BOM + 无 BOM 两种形态都要能还原（UTF-16 字节手动打包）
        let text = "server:\n  port: 22\n";
        let mut le_bytes: Vec<u8> = Vec::new();
        for unit in text.encode_utf16() {
            le_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let mut with_bom = vec![0xFF, 0xFE];
        with_bom.extend_from_slice(&le_bytes);
        for bytes in [&with_bom, &le_bytes] {
            let (decoded, enc, _, _) = detect_and_decode(bytes);
            assert_eq!(decoded, text);
            assert_eq!(enc, "UTF-16LE");
        }
    }

    #[test]
    fn detect_gbk_by_chardetng() {
        let (bytes, _, _) = encoding_rs::GBK.encode("listen = 0.0.0.0\n# 网络监听配置，端口绑定到所有网卡\nserver_name example\n");
        let (text, enc, _, _) = detect_and_decode(&bytes);
        assert_eq!(enc, "GBK");
        assert!(text.contains("网络监听配置"));
    }

    #[test]
    fn encode_roundtrip_with_bom_and_crlf() {
        let bytes = encode_content("a\nb\n", "UTF-8", true, true).unwrap();
        assert_eq!(bytes, b"\xEF\xBB\xBFa\r\nb\r\n");
        // detect_and_decode 返回原始解码文本；行尾归一化由 sftp_read_file 完成
        let (raw, enc, bom, _) = detect_and_decode(&bytes);
        assert_eq!(raw.replace("\r\n", "\n"), "a\nb\n");
        assert_eq!(enc, "UTF-8");
        assert!(bom);
        // UTF-16LE 写回：BOM + 手动打包的码元
        let bytes16 = encode_content("hi\n", "UTF-16LE", true, false).unwrap();
        assert_eq!(bytes16, vec![0xFF, 0xFE, 0x68, 0x00, 0x69, 0x00, 0x0A, 0x00]);
        let (decoded, enc, _, _) = detect_and_decode(&bytes16);
        assert_eq!(decoded, "hi\n");
        assert_eq!(enc, "UTF-16LE");
    }

    #[test]
    fn encode_gbk_rejects_unknown_encoding() {
        assert!(encode_content("x", "no-such-encoding", false, false).is_err());
    }
}
