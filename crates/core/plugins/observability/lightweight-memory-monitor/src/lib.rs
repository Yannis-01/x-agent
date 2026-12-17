//! 轻量内存监控插件：周期采集 Core 自身进程的内存、缺页次数与活跃会话数，保存为可查询的样本，
//! 并经 ITF-I16 导出指标。采样默认关闭，由三个环境变量控制。
#![warn(missing_docs)]

pub(crate) mod collector;
mod descriptor;
mod env_access;
pub(crate) mod platform;
pub(crate) mod plugin;
mod store;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::LightweightMemoryMonitorPlugin;
pub use plugin::config::{ConfigError, MemoryMonitorConfig};
pub use plugin::factory::{Activation, Factory};
pub use store::{MemorySampleStore, SampleWriter, SamplingStatus};
