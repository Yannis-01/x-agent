//! session-fork 的数据结构与错误类型。

use crate::SessionId;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct ForkedTranscriptEntry {
    pub entry_type: String,
    pub session_id: SessionId,
    pub parent_uuid: Option<String>,
    pub is_sidechain: bool,
    pub forked_from: Option<ForkSource>,
    pub git_branch: Option<String>,
    pub timestamp: String,
}

#[derive(Clone, Debug)]
pub struct ForkSource {
    pub session_id: SessionId,
    pub message_uuid: String,
}

#[derive(Clone, Debug)]
pub struct ForkResult {
    pub session_id: SessionId,
    pub title: String,
    pub fork_path: PathBuf,
    pub serialized_messages: Vec<Value>,
    pub content_replacement_records: Vec<ContentReplacementRecord>,
}

#[derive(Clone, Debug)]
pub struct ContentReplacementRecord {
    pub message_uuid: String,
    pub block_index: usize,
}

#[derive(Clone, Debug)]
pub enum ForkError {
    SessionNotFound,
    AnchorNotFound,
    InvalidInput(String),
    Persistence(String),
}
