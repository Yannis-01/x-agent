//! `session-meta-usage` 插件：记录会话首轮的静态上下文开销。

#[allow(clippy::module_inception, reason = "组件模块与所属子域同名")]
mod session_meta_usage;

pub use session_meta_usage::{
    STATIC_USAGE, SessionMetaUsage, USAGE_PLUGIN_NAME, parse_static_usage, read_static_usage,
};
