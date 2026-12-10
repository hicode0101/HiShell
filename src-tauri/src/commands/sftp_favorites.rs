//! 文件栏收藏路径：按连接配置（profileId）分组，同一配置开出的标签共用一份。
//! 整表存配置目录 sftp_favorites.json（原子写 + 备份，复用 paths 助手），
//! 增删改由前端完成后整表提交保存。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::paths;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct SftpFavoriteSides {
    #[serde(default)]
    pub local: Vec<String>,
    #[serde(default)]
    pub remote: Vec<String>,
}

fn store_path() -> std::path::PathBuf {
    paths::config_dir().join("sftp_favorites.json")
}

/// 读取全部收藏（文件不存在视为空表），键为连接配置 id
#[tauri::command]
pub fn sftp_favorites_get() -> Result<BTreeMap<String, SftpFavoriteSides>, String> {
    match paths::read_json::<BTreeMap<String, SftpFavoriteSides>>(&store_path()) {
        Ok(Some(v)) => Ok(v),
        Ok(None) => Ok(BTreeMap::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// 整表保存（前端完成增删改后调用）
#[tauri::command]
pub fn sftp_favorites_set(items: BTreeMap<String, SftpFavoriteSides>) -> Result<(), String> {
    paths::write_json(&store_path(), &items).map_err(|e| e.to_string())
}
