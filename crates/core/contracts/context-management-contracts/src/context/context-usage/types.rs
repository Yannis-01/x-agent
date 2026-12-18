//! `session-management/context/usage` 的业务属性；会话归属在外层。

use serde::{Deserialize, Serialize};

/// 一轮结束时的用量快照。
///
/// `input_usage` / `output_usage` / `cache_usage` 取自最近一次模型回复的 API usage；
/// `cache_usage` 是缓存写入与缓存命中之和。`estimate_total_usage` 是包含本轮新增消息的
/// 上下文总量估算：没有可用模型时退回最近一次 API usage 的合计。`context_window` 是该会话
/// 当前模型声明的窗口上限，与 `/context` 报告的口径一致；解析不到窗口时是 0。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    /// 最近一次模型请求的输入 token 数。
    pub input_usage: u64,
    /// 最近一次模型回复的输出 token 数。
    pub output_usage: u64,
    /// 缓存写入与缓存命中的 token 数之和。
    pub cache_usage: u64,
    /// 包含本轮新增消息的上下文总量估算。
    pub estimate_total_usage: u64,
    /// 当前模型的上下文窗口上限；解析不到时为 0，客户端按「窗口未知」处理。
    pub context_window: u64,
}
