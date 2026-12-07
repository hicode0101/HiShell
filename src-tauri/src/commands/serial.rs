//! Serial 串口终端：serialport crate 驱动。
//! 参数需求对齐 tabby-serial：端口、波特率、数据位、停止位、校验位、流控
//! （RTS/CTS 硬件流控、XON/XOFF 软件流控，可叠加）。

use std::io::{Read, Write};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tauri::{AppHandle, State};

use crate::proto::{cleanup_proto, emit_data, emit_status, ProtoHandle, ProtoKind, ProtoManager};

/// serialport-rs 的能力边界：停止位仅 1/2（无 1.5 位），校验位无 mark/space。
/// flowControl 枚举即 rtscts / xonxoff / 两者叠加，与 tabby 的 rtscts+xon+xoff 开关一一对应。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SerialOpenOpts {
    pub port: String,
    pub baud: u32,
    pub data_bits: u8,
    pub stop_bits: u8,
    pub parity: String,
    pub flow: String,
}

#[derive(serde::Serialize)]
pub struct SerialPortInfo {
    pub name: String,
    pub description: Option<String>,
}

/// 枚举本机串口（COM3、/dev/ttyUSB0 …），描述取 USB 厂商/产品信息
#[tauri::command]
pub fn serial_list() -> Result<Vec<SerialPortInfo>, String> {
    let ports = serialport::available_ports().map_err(|e| format!("枚举串口失败: {e}"))?;
    let mut out = Vec::new();
    for p in ports {
        let (name, description) = match p.port_type {
            serialport::SerialPortType::UsbPort(info) => {
                let desc = format!(
                    "{} {}",
                    info.manufacturer.clone().unwrap_or_default(),
                    info.product.clone().unwrap_or_default()
                )
                .trim()
                .to_string();
                (p.port_name, if desc.is_empty() { None } else { Some(desc) })
            }
            _ => (p.port_name, None),
        };
        out.push(SerialPortInfo { name, description });
    }
    Ok(out)
}

fn parity_of(s: &str) -> Result<serialport::Parity, String> {
    match s {
        "none" => Ok(serialport::Parity::None),
        "odd" => Ok(serialport::Parity::Odd),
        "even" => Ok(serialport::Parity::Even),
        other => Err(format!("不支持的校验位: {other}（none/odd/even）")),
    }
}

fn stop_bits_of(n: u8) -> Result<serialport::StopBits, String> {
    match n {
        1 => Ok(serialport::StopBits::One),
        2 => Ok(serialport::StopBits::Two),
        other => Err(format!("不支持的停止位: {other}（1/2）")),
    }
}

fn data_bits_of(n: u8) -> Result<serialport::DataBits, String> {
    match n {
        5 => Ok(serialport::DataBits::Five),
        6 => Ok(serialport::DataBits::Six),
        7 => Ok(serialport::DataBits::Seven),
        8 => Ok(serialport::DataBits::Eight),
        other => Err(format!("不支持的数据位: {other}（5-8）")),
    }
}

fn flow_of(s: &str) -> Result<serialport::FlowControl, String> {
    match s {
        "none" => Ok(serialport::FlowControl::None),
        "rtscts" => Ok(serialport::FlowControl::Hardware),
        "xonxoff" => Ok(serialport::FlowControl::Software),
        other => Err(format!("不支持的流控: {other}")),
    }
}

/// 打开串口：立即返回 pid，输出经 proto-data 事件推送。
/// 读泵用 250ms 超时读轮询关闭标志；写端 try_clone 出独立句柄交给写线程。
#[tauri::command]
pub fn serial_open(
    app: AppHandle,
    mgr: State<'_, ProtoManager>,
    opts: SerialOpenOpts,
) -> Result<u32, String> {
    if opts.baud == 0 {
        return Err("波特率必须大于 0".into());
    }
    let port = serialport::new(&opts.port, opts.baud)
        .data_bits(data_bits_of(opts.data_bits)?)
        .stop_bits(stop_bits_of(opts.stop_bits)?)
        .parity(parity_of(&opts.parity)?)
        .flow_control(flow_of(&opts.flow)?)
        .timeout(Duration::from_millis(250))
        .open()
        .map_err(|e| format!("打开串口 {} 失败: {e}", opts.port))?;

    let writer = port.try_clone().map_err(|e| format!("串口写端获取失败: {e}"))?;

    let pid = mgr.new_id();
    let (write_tx, mut write_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let handle = Arc::new(ProtoHandle {
        pid,
        kind: ProtoKind::Serial,
        closed: std::sync::atomic::AtomicBool::new(false),
        write_tx,
        resize_tx: std::sync::Mutex::new(None),
    });
    mgr.insert(pid, handle.clone());
    crate::logger::log(&format!(
        "serial_open pid={pid} port={} baud={} db={} sb={} parity={} flow={}",
        opts.port, opts.baud, opts.data_bits, opts.stop_bits, opts.parity, opts.flow
    ));

    // 写线程：终端输入 → 串口；写失败（设备拔出等）置关闭标志，读泵随即收尾
    {
        let handle_w = handle.clone();
        std::thread::spawn(move || {
            let mut writer = writer;
            while let Some(bytes) = write_rx.blocking_recv() {
                if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                    handle_w.closed.store(true, Ordering::Relaxed);
                    break;
                }
            }
        });
    }

    // 读泵：串口 → 前端（阻塞线程，超时读轮询关闭标志）
    {
        let mgr2 = ProtoManager::clone(&mgr);
        let app_r = app.clone();
        let handle_r = handle.clone();
        std::thread::spawn(move || {
            let mut port = port;
            let mut buf = [0u8; 8192];
            loop {
                if handle_r.closed.load(Ordering::Relaxed) {
                    break;
                }
                match port.read(&mut buf) {
                    Ok(0) => {} // 超时窗口内无数据，继续轮询
                    Ok(n) => emit_data(&app_r, pid, &buf[..n]),
                    Err(e) => {
                        let kind = e.kind();
                        if kind != std::io::ErrorKind::TimedOut && kind != std::io::ErrorKind::WouldBlock {
                            crate::logger::log(&format!("pid={pid} 串口读错误: {e}"));
                            break;
                        }
                    }
                }
            }
            let msg = if handle_r.closed.load(Ordering::Relaxed) {
                "用户断开"
            } else {
                "串口已断开（读取失败或设备被移除）"
            };
            cleanup_proto(&mgr2, pid, &app_r, msg);
        });
    }

    emit_status(&app, pid, "connected", None);
    Ok(pid)
}
