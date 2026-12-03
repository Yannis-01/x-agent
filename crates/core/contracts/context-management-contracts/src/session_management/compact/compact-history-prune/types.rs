//! compact-history-prune 的裁剪结果。

use crate::session_management::session::Message;

/// 发送前历史裁剪采用的档位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryPruneStage {
    None,
    Soft,
    Hard,
}

/// 发布方发送前投影使用的裁剪结果，包含处理后的消息和裁剪统计。
pub struct HistoryPruneResult {
    pub messages: Vec<Message>,
    pub stage: HistoryPruneStage,
    pub estimated_tokens_freed: u64,
    pub soft_trimmed_results: u32,
    pub hard_trimmed_results: u32,
}
