//! Proto 会话：Serial / Telnet 终端的共享会话管理（对齐 local.rs 的模式）。
//! 两者共用一个 id 空间与一对事件：proto-data（base64 下行）、proto-status（状态）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use tokio::sync::mpsc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ProtoKind {
    Serial,
    Telnet,
}

impl ProtoKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProtoKind::Serial => "serial",
            ProtoKind::Telnet => "telnet",
        }
    }
}

pub struct ProtoHandle {
    pub pid: u32,
    pub kind: ProtoKind,
    pub closed: AtomicBool,
    /// 终端输入写通道（telnet：经协议任务发出；serial：写线程消费）
    pub write_tx: mpsc::UnboundedSender<Vec<u8>>,
    /// telnet 终端尺寸变化（NAWS 子协商）；serial 无 PTY 概念，恒为空
    pub resize_tx: Mutex<Option<mpsc::UnboundedSender<(u16, u16)>>>,
}

#[derive(Default)]
struct ProtoInner {
    next_id: AtomicU64,
    items: Mutex<HashMap<u32, Arc<ProtoHandle>>>,
}

/// 全局 proto 会话管理器（tauri State，可克隆进线程）
#[derive(Default, Clone)]
pub struct ProtoManager {
    inner: Arc<ProtoInner>,
}

impl ProtoManager {
    pub fn new_id(&self) -> u32 {
        (self.inner.next_id.fetch_add(1, Ordering::Relaxed) + 1) as u32
    }
    pub fn get(&self, pid: u32) -> Option<Arc<ProtoHandle>> {
        self.inner.items.lock().unwrap().get(&pid).cloned()
    }
    pub fn insert(&self, pid: u32, handle: Arc<ProtoHandle>) {
        self.inner.items.lock().unwrap().insert(pid, handle);
    }
    fn remove(&self, pid: u32) -> Option<Arc<ProtoHandle>> {
        self.inner.items.lock().unwrap().remove(&pid)
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProtoDataEvent {
    pub pid: u32,
    pub data: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProtoStatusEvent {
    pub pid: u32,
    pub status: String, // connected / disconnected
    pub message: Option<String>,
}

pub fn emit_status(app: &AppHandle, pid: u32, status: &str, message: Option<&str>) {
    let _ = app.emit(
        "proto-status",
        ProtoStatusEvent { pid, status: status.into(), message: message.map(Into::into) },
    );
}

pub fn emit_data(app: &AppHandle, pid: u32, bytes: &[u8]) {
    let _ = app.emit(
        "proto-data",
        ProtoDataEvent { pid, data: base64::engine::general_purpose::STANDARD.encode(bytes) },
    );
}

/// 清理会话注册并通知前端断开（幂等：已移除的 pid 不重复广播）
pub fn cleanup_proto(mgr: &ProtoManager, pid: u32, app: &AppHandle, message: &str) {
    if let Some(handle) = mgr.remove(pid) {
        handle.closed.store(true, Ordering::Relaxed);
        emit_status(app, pid, "disconnected", Some(message));
    }
}
