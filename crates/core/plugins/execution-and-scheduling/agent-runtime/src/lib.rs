//! Agent Runtime 的公开入口。`v2` 提供进程内 Runtime 与 Loop；`descriptor` 和 `plugin` 暴露插件的目录身份与 Cordis 适配入口。
mod descriptor;
mod env_access;
pub mod maintenance;
pub mod plugin;
pub mod v2;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, AgentRuntimePlugin, RecoveryPlugin};
pub use v2::loop_runtime::{DefaultLoopFactory, LOG_TARGET};
pub use v2::runtime::recovery::{DeviceAdmission, device_admission, with_device_admission};
pub use v2::runtime::{AgentHandle, AgentRuntime, AgentRuntimeController};
pub use v2::{
    AgentFailedEvent, AgentIdleEvent, QueueConsumed, QueueConsumedEvent, QueueSnapshot,
    QueueSnapshotEvent, QueuedInput,
};
pub mod dispatch_supervisor;
pub mod dispatch_work;
