use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};

use crate::error::AppError;
use crate::ssh::{self, Sessions, Transfers};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueItem {
    pub sid: u32,
    pub direction: String, // upload | download
    #[serde(default)]
    pub is_dir: bool,
    #[serde(default)]
    pub size: u64,
    #[serde(rename = "localPath")]
    pub local_path: String,
    #[serde(rename = "remotePath")]
    pub remote_path: String,
    /// 断点续传：从已传字节数处继续（对齐目标端已有的部分文件）
    #[serde(default)]
    pub resume: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Enqueued {
    pub tid: u64,
    #[serde(rename = "localPath")]
    pub local_path: String,
    #[serde(rename = "remotePath")]
    pub remote_path: String,
    pub size: u64,
}

/// 入队传输：目录聚合为单个批次任务（队列一行、并发池流水），单文件保持原路径
#[tauri::command]
pub async fn transfer_enqueue(
    app: AppHandle,
    sessions: State<'_, Sessions>,
    transfers: State<'_, Transfers>,
    item: EnqueueItem,
) -> Result<Vec<Enqueued>, String> {
    let Some(session) = sessions.0.get(item.sid) else { return Err("会话不存在".into()) };
    let sftp = ssh::get_sftp(&session).await.map_err(|e| e.to_string())?;

    // 目录判定以真实元数据为准（前端 is_dir 仅作参考）
    let is_dir = if item.direction == "upload" {
        tokio::fs::metadata(&item.local_path).await.map(|m| m.is_dir()).unwrap_or(false)
    } else {
        sftp.metadata(&item.remote_path).await.map(|m| m.is_dir()).unwrap_or(false)
    };

    if is_dir {
        // 目录：后台任务自行展开清单并上报总字节量，立即返回一行占位（size=0）
        let tid = transfers.0.new_id();
        let state = Arc::new(ssh::TransferState {
            total: AtomicU64::new(0),
            transferred: Default::default(),
            paused: Default::default(),
            cancelled: Default::default(),
        });
        transfers.0.items.lock().unwrap().insert(tid, state);
        let app2 = app.clone();
        let transfers2 = transfers.0.clone();
        let session2 = session.clone();
        let direction = item.direction.clone();
        let local_path = item.local_path.clone();
        let remote_path = item.remote_path.clone();
        let resume = item.resume;
        tokio::spawn(ssh::run_batch_transfer(app2, transfers2, session2, tid, direction, local_path.clone(), remote_path.clone(), resume));
        return Ok(vec![Enqueued { tid, local_path, remote_path, size: 0 }]);
    }

    // 单文件：总大小直接取元数据，一个任务一个文件
    let size = if item.direction == "upload" {
        tokio::fs::metadata(&item.local_path).await.map(|m| m.len()).unwrap_or(0)
    } else {
        sftp.metadata(&item.remote_path).await.ok().and_then(|m| m.size).unwrap_or(0)
    };
    let tid = transfers.0.new_id();
    let state = Arc::new(ssh::TransferState {
        total: AtomicU64::new(size),
        transferred: Default::default(),
        paused: Default::default(),
        cancelled: Default::default(),
    });
    transfers.0.items.lock().unwrap().insert(tid, state);
    let app2 = app.clone();
    let transfers2 = transfers.0.clone();
    let session2 = session.clone();
    let direction = item.direction.clone();
    let local_path = item.local_path.clone();
    let remote_path = item.remote_path.clone();
    let resume = item.resume;
    tokio::spawn(ssh::run_transfer(app2, transfers2, session2, tid, direction, local_path.clone(), remote_path.clone(), resume));
    Ok(vec![Enqueued { tid, local_path, remote_path, size }])
}

#[tauri::command]
pub async fn transfer_pause(transfers: State<'_, Transfers>, tid: u64) -> Result<(), String> {
    if let Some(state) = transfers.0.get(tid) {
        state.paused.store(true, Ordering::Relaxed);
        Ok(())
    } else {
        Err("任务不存在".into())
    }
}

#[tauri::command]
pub async fn transfer_resume(transfers: State<'_, Transfers>, tid: u64) -> Result<(), String> {
    if let Some(state) = transfers.0.get(tid) {
        state.paused.store(false, Ordering::Relaxed);
        Ok(())
    } else {
        Err("任务不存在".into())
    }
}

#[tauri::command]
pub async fn transfer_cancel(transfers: State<'_, Transfers>, tid: u64) -> Result<(), String> {
    if let Some(state) = transfers.0.get(tid) {
        state.cancelled.store(true, Ordering::Relaxed);
        state.paused.store(false, Ordering::Relaxed);
        Ok(())
    } else {
        Err("任务不存在".into())
    }
}

#[allow(unused)]
fn unused(e: AppError) -> String {
    e.to_string()
}
