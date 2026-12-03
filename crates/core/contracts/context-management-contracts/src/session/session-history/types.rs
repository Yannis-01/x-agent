//! session-history 的数据结构与错误类型。

use crate::session::MessageId;
use crate::session::file_backup::DiffStats;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 按消息定位的可逆变更。服务键持久化后仍可按注册表路由。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReversibleEffect {
    pub message_id: MessageId,
    pub service_key: String,
    pub payload: Value,
    pub recorded_at: String,
    /// 回退该变更时展示的说明。
    pub description: String,
}

#[derive(Clone, Debug)]
pub struct EffectRange {
    pub from: MessageId,
    pub to: Option<MessageId>,
}

#[derive(Clone, Debug)]
pub struct CheckpointCtx {
    pub message_id: MessageId,
    pub reason: String,
    pub label: Option<String>,
    pub cut_message_id: Option<MessageId>,
    pub step_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct EffectRollbackReport {
    pub rolled_back: u32,
    pub skipped: u32,
    pub checkpoint_reason: Option<String>,
    pub checkpoint_step_id: Option<String>,
    pub diff_stats: Option<DiffStats>,
}

#[derive(Clone, Debug)]
pub enum HistoryError {
    Io(String),
    UnknownService(String),
    Service(String, String),
}
