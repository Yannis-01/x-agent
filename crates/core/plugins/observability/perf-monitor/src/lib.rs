//! 性能监控插件：1:1 复刻旧系统 `/perf` 五接口。进程级采样、内存环形缓冲、
//! JSONL 持久化与热点聚合；行为基线见仓库根 `old_perf.md`。

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};

mod config;
pub use config::{ConfigError, PerfConfig};

mod env_access;

mod events;

mod jsonl;

#[allow(dead_code)]
mod hotspots;

mod http;
pub use http::HTTP_ROUTES;

mod state;

mod platform;

mod ring;

#[allow(dead_code)]
mod timeline;

mod sampler;

mod plugin;
pub use plugin::{Activation, ActivationError, Factory, PerfMonitorPlugin};
