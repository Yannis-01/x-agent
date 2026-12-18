//! 响应式压缩模块入口：声明子模块并重新导出公开类型。

pub(crate) mod config;
pub(crate) mod detect;
mod footprint;
#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod reactive;
pub(crate) mod state;
pub(crate) mod trim;

pub use reactive::CompactReactive;
pub use trim::TRIMMED_RESULT_PLACEHOLDER;
