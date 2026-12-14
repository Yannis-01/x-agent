//! 沙箱执行插件：为通用命令沙箱选择本机的沙箱程序并运行命令。
//!
//! 插件不知道限制从哪里来，也不替调用方做任何取舍。它只报告事实：本机
//! 有哪种沙箱、规则需要哪种模式、哪些限制无法执行；调用方决定之后，
//! 它把统一参数翻译成所选沙箱的格式并启动命令。
//!
//! 本 crate 不依赖任何沙箱程序的源码：HyperShell 通过常驻进程的协议接入，
//! WinRestrictedSandbox 通过命令行程序接入。
extern crate self as codeagent_plugin_hypershell;

pub mod backend;
pub(crate) mod daemon;
mod descriptor;
pub mod executor;
pub mod layout;
pub(crate) mod protocol;
pub mod read_scope;
pub mod registry;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, SandboxRuntimeConfig, SandboxRuntimePlugin};