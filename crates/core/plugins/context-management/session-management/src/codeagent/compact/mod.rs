//! `compact` 插件从会话上下文生成压缩摘要，通过 tracing 输出流程与耗时。
//!
//! `register_engine` 注册所有会话共用的引擎；`request_compaction` 生成摘要后写回
//! session 的压缩边界与摘要消息。

pub(crate) mod commit_ticket;
#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod compact;

pub use crate::plugin::codeagent::compact::CompactPlugin;
pub use compact::Compact;
pub use compact::compaction_policy_fingerprint;
pub(crate) use compact::{
    COMPACT_SUMMARY_PREFIX, boundary_message, compact_error_kind, summary_message,
};
