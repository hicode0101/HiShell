//! Telnet 终端：RFC 854/855 最小协议实现，协商逻辑严格对齐 tabby-telnet：
//! - 检测到 IAC 进入协议模式后，主动发送 DO SUPPRESS_GO_AHEAD、WILL TERMINAL_TYPE、WILL NAWS
//! - WILL SGA/ECHO → 接受（DO）；其余 WILL → 拒绝（DONT）
//! - DO NAWS → WILL NAWS + 上报窗口尺寸子协商；DO ECHO → 本地回显 + WILL ECHO；
//!   DO TERMINAL_TYPE → WILL；其余 → WONT
//! - DONT/WONT ECHO → 关本地回显并回应 WONT/DONT
//! - 终端类型子协商：XTERM-256COLOR
//! - 命令序列跨 TCP 分段有缓冲；数据流中 IAC IAC 还原为单个 0xFF；用户输入 0xFF 转义为 IAC IAC

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tauri::{AppHandle, State};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::proto::{cleanup_proto, emit_data, emit_status, ProtoHandle, ProtoKind, ProtoManager};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelnetOpenOpts {
    pub host: String,
    pub port: u16,
}

/* ---------------- 协议常量（RFC 854/856） ---------------- */

const IAC: u8 = 255;
const DONT: u8 = 254;
const DO: u8 = 253;
const WONT: u8 = 252;
const WILL: u8 = 251;
const SB: u8 = 250;
const SE: u8 = 240;

const OPT_ECHO: u8 = 0x01;
const OPT_SUPPRESS_GO_AHEAD: u8 = 0x03;
const OPT_TERMINAL_TYPE: u8 = 0x18;
const OPT_NAWS: u8 = 0x1f;
const TTYPE_IS: u8 = 0; // SUBOPTION 终端类型应答首字节（IS）
const TTYPE_SEND: u8 = 1; // 服务端请求终端类型（SEND）
const TERMINAL_TYPE: &str = "XTERM-256COLOR";

fn iac2(cmd: u8, opt: u8) -> Vec<u8> {
    vec![IAC, cmd, opt]
}

fn naws_bytes(width: u16, height: u16) -> Vec<u8> {
    vec![
        IAC, SB, OPT_NAWS,
        (width >> 8) as u8, (width & 0xff) as u8,
        (height >> 8) as u8, (height & 0xff) as u8,
        IAC, SE,
    ]
}

fn ttype_bytes() -> Vec<u8> {
    let mut v = vec![IAC, SB, OPT_TERMINAL_TYPE, TTYPE_IS];
    v.extend_from_slice(TERMINAL_TYPE.as_bytes());
    v.extend_from_slice(&[IAC, SE]);
    v
}

/// 用户输入中的 0xFF 按协议转义为 IAC IAC
fn escape_iac(data: &[u8]) -> Vec<u8> {
    if !data.contains(&IAC) {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len() + 4);
    for &b in data {
        if b == IAC {
            out.extend_from_slice(&[IAC, IAC]);
        } else {
            out.push(b);
        }
    }
    out
}

/* ---------------- 协议状态机 ---------------- */

#[derive(Default)]
struct TelnetOutput {
    /// 透传给终端的普通数据
    payload: Vec<u8>,
    /// 需要写回 socket 的应答（协商/子协商）
    responses: Vec<Vec<u8>>,
}

struct TelnetProto {
    /// 是否已进入协议模式（首个以 IAC 开头的数据块触发）
    active: bool,
    /// 我方主动发起、等待对端 WILL/WONT/DONT 应答的协商（收到即摘除，不再应答）
    requested: HashSet<u8>,
    /// 我方已发出 WILL 的选项（DO 到达时不重复发送，防协商死循环）
    offered: HashSet<u8>,
    /// 我方已确认接受的 DO 协商（重复 WILL 到达时不重复应答）
    accepted: HashSet<u8>,
    /// 客户端本地回显（收到 DO ECHO 后开启）
    echo_local: bool,
    /// 终端尺寸（NAWS 上报）
    dims: Option<(u16, u16)>,
    /// 跨 TCP 分段的未解析缓冲
    buf: Vec<u8>,
}

impl TelnetProto {
    fn new() -> Self {
        let mut requested = HashSet::new();
        requested.insert(OPT_SUPPRESS_GO_AHEAD); // 已发 DO SGA，应答 WILL/WONT SGA 时跳过
        requested.insert(OPT_TERMINAL_TYPE); // 已发 WILL TT，应答 DO/DONT TT 时跳过
        let mut offered = HashSet::new();
        offered.insert(OPT_TERMINAL_TYPE);
        offered.insert(OPT_NAWS);
        TelnetProto {
            active: false,
            requested,
            offered,
            accepted: HashSet::new(),
            echo_local: false,
            dims: None,
            buf: Vec::new(),
        }
    }

    /// 处理一段下行数据：解析协议命令，返回终端数据与 socket 应答
    fn process(&mut self, chunk: &[u8]) -> TelnetOutput {
        self.buf.extend_from_slice(chunk);
        let mut out = TelnetOutput::default();

        // 对齐 tabby：只有数据块以 IAC 开头才进入协议模式；否则整块视为普通数据
        if !self.active {
            if self.buf.first() != Some(&IAC) {
                return TelnetOutput { payload: std::mem::take(&mut self.buf), responses: Vec::new() };
            }
            self.active = true;
            out.responses.push(iac2(DO, OPT_SUPPRESS_GO_AHEAD));
            out.responses.push(iac2(WILL, OPT_TERMINAL_TYPE));
            out.responses.push(iac2(WILL, OPT_NAWS));
        }

        let n = self.buf.len();
        let mut i = 0; // 解析游标
        let mut flush = 0; // 已透传普通数据的边界
        while i < n {
            if self.buf[i] != IAC {
                i += 1;
                continue;
            }
            if i + 1 >= n {
                break; // 命令不完整，等待后续分段
            }
            let cmd = self.buf[i + 1];
            if cmd == IAC {
                // IAC IAC → 数据流中的单个 0xFF
                out.payload.extend_from_slice(&self.buf[flush..i]);
                out.payload.push(IAC);
                i += 2;
                flush = i;
                continue;
            }
            match cmd {
                WILL | WONT | DO | DONT => {
                    if i + 2 >= n {
                        break;
                    }
                    out.payload.extend_from_slice(&self.buf[flush..i]);
                    let opt = self.buf[i + 2];
                    self.handle_option(cmd, opt, &mut out);
                    i += 3;
                    flush = i;
                }
                SB => {
                    // 子选项以 IAC SE 结束；内容中的 IAC IAC 为转义（严格协议）
                    if i + 2 >= n {
                        break;
                    }
                    let mut j = i + 2;
                    let mut end = None;
                    while j + 1 < n {
                        if self.buf[j] == IAC {
                            if self.buf[j + 1] == SE {
                                end = Some(j);
                                break;
                            }
                            if self.buf[j + 1] == IAC {
                                j += 2;
                                continue;
                            }
                        }
                        j += 1;
                    }
                    let Some(end) = end else { break };
                    out.payload.extend_from_slice(&self.buf[flush..i]);
                    let opt = self.buf[i + 2];
                    // 先复制子选项内容再调 handle_suboption（避免同时可变/不可变借用 self）
                    let value = self.buf[i + 3..end].to_vec();
                    self.handle_suboption(opt, &value, &mut out);
                    i = end + 2;
                    flush = i;
                }
                _ => {
                    // GA / NOP / BRK 等单字节命令：忽略
                    out.payload.extend_from_slice(&self.buf[flush..i]);
                    i += 2;
                    flush = i;
                }
            }
        }
        if i >= n {
            out.payload.extend_from_slice(&self.buf[flush..]);
            self.buf.clear();
        } else {
            // 尾部是未完成的命令序列：透传其前的普通文本，保留命令字节到下次
            out.payload.extend_from_slice(&self.buf[flush..i]);
            self.buf.drain(..i);
        }
        out
    }

    fn handle_option(&mut self, cmd: u8, opt: u8, out: &mut TelnetOutput) {
        // 我方发起的协商得到对端应答 → 无需再应答（对齐 tabby requestedOptions）；
        // 例外：我方 WILL NAWS 被对端 DO 确认时，补发一次当前窗口尺寸（激活后的唯一上报时机）
        if self.requested.remove(&opt) {
            if cmd == DO && opt == OPT_NAWS {
                if let Some((w, h)) = self.dims {
                    out.responses.push(naws_bytes(w, h));
                }
            }
            return;
        }
        match cmd {
            WILL => match opt {
                // 仅接受 SGA / ECHO，其余一律拒绝
                OPT_SUPPRESS_GO_AHEAD | OPT_ECHO => {
                    if self.accepted.insert(opt) {
                        out.responses.push(iac2(DO, opt));
                    }
                    // 服务端 WILL ECHO：由服务端回显，关闭本地回显
                    if opt == OPT_ECHO {
                        self.echo_local = false;
                    }
                }
                _ => out.responses.push(iac2(DONT, opt)),
            },
            WONT => out.responses.push(iac2(DONT, opt)),
            DO => match opt {
                OPT_NAWS => {
                    if self.offered.insert(opt) {
                        out.responses.push(iac2(WILL, opt));
                    }
                    if let Some((w, h)) = self.dims {
                        out.responses.push(naws_bytes(w, h));
                    }
                }
                // 服务端要求客户端回显 → 本地回显并应答 WILL ECHO
                OPT_ECHO => {
                    if self.offered.insert(opt) {
                        out.responses.push(iac2(WILL, opt));
                    }
                    self.echo_local = true;
                }
                OPT_TERMINAL_TYPE => {
                    if self.offered.insert(opt) {
                        out.responses.push(iac2(WILL, opt));
                    }
                }
                _ => out.responses.push(iac2(WONT, opt)),
            },
            DONT => {
                if opt == OPT_ECHO {
                    self.echo_local = false;
                }
                out.responses.push(iac2(WONT, opt));
            }
            _ => {}
        }
    }

    fn handle_suboption(&mut self, opt: u8, value: &[u8], out: &mut TelnetOutput) {
        // 终端类型协商：服务端 SEND → 回 IS XTERM-256COLOR
        if opt == OPT_TERMINAL_TYPE && value.first() == Some(&TTYPE_SEND) {
            out.responses.push(ttype_bytes());
        }
    }
}

/* ---------------- 会话任务 ---------------- */

async fn run_telnet(
    app: AppHandle,
    mgr: ProtoManager,
    pid: u32,
    host: String,
    port: u16,
    mut write_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut resize_rx: mpsc::UnboundedReceiver<(u16, u16)>,
    handle: Arc<ProtoHandle>,
) {
    let connect = tokio::time::timeout(
        Duration::from_secs(15),
        TcpStream::connect((host.as_str(), port)),
    )
    .await;
    let stream = match connect {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            cleanup_proto(&mgr, pid, &app, &format!("连接 {host}:{port} 失败: {e}"));
            return;
        }
        Err(_) => {
            cleanup_proto(&mgr, pid, &app, &format!("连接 {host}:{port} 超时"));
            return;
        }
    };
    crate::logger::log(&format!("pid={pid} telnet 已连接 {host}:{port}"));
    emit_status(&app, pid, "connected", None);

    let (mut reader, mut writer) = stream.into_split();
    let mut proto = TelnetProto::new();
    let mut buf = [0u8; 8192];

    loop {
        tokio::select! {
            // 周期检查关闭标志（断开命令置位后收敛循环）
            _ = tokio::time::sleep(Duration::from_millis(300)) => {
                if handle.closed.load(Ordering::Relaxed) {
                    break;
                }
            }
            Some((cols, rows)) = resize_rx.recv() => {
                proto.dims = Some((cols, rows));
                if proto.active {
                    let (w, h) = (cols, rows);
                    if writer.write_all(&naws_bytes(w, h)).await.is_err() {
                        break;
                    }
                }
            }
            Some(bytes) = write_rx.recv() => {
                // 用户输入：0xFF 按协议转义后发送；本地回显开启时同步回显到终端
                let escaped = escape_iac(&bytes);
                if writer.write_all(&escaped).await.is_err() {
                    handle.closed.store(true, Ordering::Relaxed);
                    break;
                }
                if proto.echo_local {
                    emit_data(&app, pid, &bytes);
                }
            }
            read = reader.read(&mut buf) => {
                match read {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let out = proto.process(&buf[..n]);
                        if !out.payload.is_empty() {
                            emit_data(&app, pid, &out.payload);
                        }
                        let mut failed = false;
                        for resp in out.responses {
                            if writer.write_all(&resp).await.is_err() {
                                failed = true;
                                break;
                            }
                        }
                        if failed {
                            handle.closed.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            }
        }
    }
    cleanup_proto(&mgr, pid, &app, "连接已关闭");
}

/// 打开 telnet 连接：立即返回 pid，连接结果经 proto-status 事件推送
#[tauri::command]
pub async fn telnet_open(
    app: AppHandle,
    mgr: State<'_, ProtoManager>,
    opts: TelnetOpenOpts,
) -> Result<u32, String> {
    let host = opts.host.trim().to_string();
    if host.is_empty() {
        return Err("主机地址不能为空".into());
    }
    let pid = mgr.new_id();
    let (write_tx, write_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (resize_tx, resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();
    let handle = Arc::new(ProtoHandle {
        pid,
        kind: ProtoKind::Telnet,
        closed: std::sync::atomic::AtomicBool::new(false),
        write_tx,
        resize_tx: std::sync::Mutex::new(Some(resize_tx)),
    });
    mgr.insert(pid, handle.clone());
    let mgr2 = ProtoManager::clone(&mgr);
    tauri::async_runtime::spawn(run_telnet(app, mgr2, pid, host, opts.port, write_rx, resize_rx, handle));
    Ok(pid)
}
