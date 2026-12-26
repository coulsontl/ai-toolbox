//! Pi 会话读取层。
//!
//! Pi 与 Oh My Pi / OmO Native 共用同一份 senpi 引擎 JSONL 会话格式；实现全在
//! [`super::oh_my_pi`]，这里只把 Pi 的 [`PI_IDENTITY`]（provider id、resume 命令、
//! `session_info` 标题格式、分开的 `provider`/`modelId` 字段）传给共享实现。

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::oh_my_pi::{self, PI_IDENTITY};
use super::{SessionMessage, SessionMeta};

pub fn scan_sessions(root: &Path) -> Vec<SessionMeta> {
    oh_my_pi::scan_sessions_for(root, PI_IDENTITY)
}

pub fn scan_recent_sessions(root: &Path, limit: usize) -> Vec<SessionMeta> {
    oh_my_pi::scan_recent_sessions_for(root, limit, PI_IDENTITY)
}

pub fn load_messages(path: &Path) -> Result<Vec<SessionMessage>, String> {
    oh_my_pi::load_messages_for(path, PI_IDENTITY)
}

pub fn scan_messages_for_query(path: &Path, query_lower: &str) -> Result<bool, String> {
    oh_my_pi::scan_messages_for_query_for(path, query_lower, PI_IDENTITY)
}

pub fn delete_session(path: &Path) -> Result<(), String> {
    oh_my_pi::delete_session(path)
}

pub fn rename_session(source_path: &str, next_title: &str) -> Result<(), String> {
    oh_my_pi::rename_session_for(source_path, next_title, PI_IDENTITY)
}

pub fn export_native_snapshot(root: &Path, session_path: &Path) -> Result<Value, String> {
    oh_my_pi::export_native_snapshot(root, session_path)
}

pub fn import_native_snapshot(
    root: &Path,
    session_id: &str,
    snapshot: &Value,
) -> Result<PathBuf, String> {
    oh_my_pi::import_native_snapshot_for(root, session_id, snapshot, PI_IDENTITY)
}
