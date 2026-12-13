//! 进程启动阶段和 Cordis 运行阶段共享同一个环境变量管理实例。
mod descriptor;
mod startup;
pub use startup::StartupEnvironment;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use environment_management_contracts::{
    EnvironmentProvider, EnvironmentRegistry, EnvironmentWriter,
};
pub use plugin::{Activation, EnvironmentManagementPlugin, Factory};
