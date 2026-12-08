//! `context/usage` 的载荷。

use crate::SessionId;

/// 一轮结束时的用量快照。
///
/// `input_usage` / `output_usage` / `cache_usage` 取自最近一次模型回复的 API usage；
/// `cache_usage` 是缓存写入与缓存命中之和。`estimate_total_usage` 是包含本轮新增消息的
/// 上下文总量估算：没有可用模型时退回最近一次 API usage 的合计。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextUsage {
    /// 产生这次用量的会话。
    pub session_id: SessionId,
    /// 最近一次模型请求的输入 token 数。
    pub input_usage: u64,
    /// 最近一次模型回复的输出 token 数。
    pub output_usage: u64,
    /// 缓存写入与缓存命中的 token 数之和。
    pub cache_usage: u64,
    /// 包含本轮新增消息的上下文总量估算。
    pub estimate_total_usage: u64,
}
