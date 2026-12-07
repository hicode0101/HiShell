//! Proto 会话通用命令：Serial / Telnet 共用的写入、尺寸、断开。

use std::sync::atomic::Ordering;
use base64::Engine;
use tauri::{AppHandle, State};

use crate::proto::{cleanup_proto, ProtoManager};

/// 终端输入写入（base64）
#[tauri::command]
pub async fn proto_write(mgr: State<'_, ProtoManager>, pid: u32, data: String) -> Result<(), String> {
    let handle = mgr.get(pid).ok_or("会话不存在")?;
    if handle.closed.load(Ordering::Relaxed) {
        return Err("会话已断开".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&data)
        .map_err(|e| format!("数据解码失败: {e}"))?;
    handle.write_tx.send(bytes).map_err(|e| format!("写入失败: {e}"))
}

/// 终端尺寸变化（telnet → NAWS 子协商；serial 无 PTY，忽略）
#[tauri::command]
pub async fn proto_resize(mgr: State<'_, ProtoManager>, pid: u32, cols: u16, rows: u16) -> Result<(), String> {
    let handle = mgr.get(pid).ok_or("会话不存在")?;
    if let Some(tx) = handle.resize_tx.lock().unwrap().as_ref() {
        let _ = tx.send((cols.max(2), rows.max(2)));
    }
    Ok(())
}

/// 断开会话：置关闭标志，读泵/协议任务自行收敛并广播状态
#[tauri::command]
pub async fn proto_stop(app: AppHandle, mgr: State<'_, ProtoManager>, pid: u32) -> Result<(), String> {
    if mgr.get(pid).is_some() {
        cleanup_proto(&ProtoManager::clone(&mgr), pid, &app, "用户断开");
    }
    Ok(())
}
