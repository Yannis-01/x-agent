//! 预备摘要模块入口：声明子模块并重新导出公开类型。

pub(crate) mod config;
#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod prepare;
pub(crate) mod state;
pub(crate) mod validate;

pub use prepare::CompactPrepare;
