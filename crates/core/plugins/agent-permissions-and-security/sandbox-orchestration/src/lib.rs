//! 沙箱业务插件：决定命令是否进沙箱，并把用户配置的规则整理成统一参数。
//!
//! 插件监听工具执行事件。每次命令工具被调用时，它读取沙箱配置并判断：
//! 不进沙箱的命令原样交给命令工具；进沙箱的命令由它准备好命令和限制，
//! 交给沙箱执行插件运行，再把结果整理成命令工具的格式返回。
//!
//! 所有业务取舍都在这里：沙箱不可用时怎么办、提权模式不可用时是否降级、
//! 所选沙箱不支持的规则是否去掉。执行插件只报告事实。
extern crate self as codeagent_plugin_sandbox_orchestration;

mod admission;
mod command;
mod decision;
mod descriptor;
mod orchestrator;
mod outcome;
mod plugin;
mod restrictions;
mod settings;
pub mod state;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, SandboxOrchestrationConfig, SandboxOrchestrationPlugin,
};
pub use plugin::interceptor::{BASH_TOOL_NAME, POWERSHELL_TOOL_NAME};
pub use settings::SandboxSettings;