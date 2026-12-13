//! hypershell 工具沙箱插件（P1 讨论骨架）。
//!
//! 以协议边界接入宿主侧 `hypershell serve --stdio` 守护进程，实现
//! `SubprocessExecutor`（服务槽 `codeagent.process.subprocess`），为
//! tool-shell / hook-management 的工具进程提供 Landlock+seccomp+cgroup
//! 隔离。本 crate 不依赖 hypershell 源码，二进制由运行环境分发。
extern crate self as codeagent_plugin_hypershell;

mod daemon;
mod descriptor;
pub mod executor;
pub mod plugin;
mod protocol;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, HypershellConfig, HypershellPlugin};

mod env_access;
