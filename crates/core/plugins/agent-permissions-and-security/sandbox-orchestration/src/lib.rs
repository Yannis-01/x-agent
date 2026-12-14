//! 沙箱业务插件：决定命令是否进沙箱，并把用户配置的规则整理成统一参数。
//!
//! 插件监听命令工具的“创建进程”事件。命令工具每次要创建进程时都会发
//! 出它，前台命令和后台任务都一样。插件读取沙箱配置并判断：不进沙箱的
//! 命令让命令工具照常启动；进沙箱的命令由它整理好限制，交给沙箱执行
//! 插件启动，再把沙箱里的进程交还给命令工具。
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
pub use outcome::REFUSED_EXIT_CODE;
pub use plugin::{
    Activation, Factory, SandboxOrchestrationConfig, SandboxOrchestrationPlugin,
};
pub use settings::SandboxSettings;
