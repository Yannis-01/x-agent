//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_sandbox_isolation;

/// 沙箱插件诊断日志的统一 target；由宿主的本机诊断白名单接收。
///
/// 日志只写固定事件名和故障类别。插件包路径、进程参数和错误原文都不进入日志。
pub const LOG_TARGET: &str = "codeagent_sandbox";

pub mod executor;
pub mod plugin;
pub mod wasm_host;
pub mod worker_host;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
