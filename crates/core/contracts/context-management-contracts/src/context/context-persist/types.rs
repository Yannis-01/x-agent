//! context-persist 的数据结构与错误类型。

use crate::pending_deps::ToolUseId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentReplacementRecord {
    pub kind: String,
    pub tool_use_id: ToolUseId,
    pub replacement: String,
}

/// 工具结果落盘成功回执。
#[derive(Clone, Debug, Serialize)]
pub struct PersistedToolResult {
    pub filepath: String,
    pub original_size: usize,
    pub is_json: bool,
    pub preview: String,
    pub has_more: bool,
}

/// 工具结果落盘失败回执。
#[derive(Clone, Debug, Serialize)]
pub struct PersistToolResultError {
    pub failure_stage: &'static str,
    pub errno: Option<String>,
    pub retryable: bool,
}
