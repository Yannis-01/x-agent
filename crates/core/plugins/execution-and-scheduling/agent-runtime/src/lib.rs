//! Agent Runtime 的公开入口。`v1` 保留迁移期的持久 Turn 实现，`v2` 是新增的 Runtime 与 Loop；`descriptor` 和 `plugin` 由两者共用。
mod descriptor;
pub mod plugin;
pub mod v1;
pub mod v2;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, AgentRuntimePlugin};
pub use v2::loop_runtime::{DefaultLoopFactory, LOG_TARGET};
pub use v2::runtime::{AgentHandle, AgentRuntime, AgentRuntimeController};
pub use v2::{
    QueueConsumed, QueueConsumedEvent, QueueSnapshot, QueueSnapshotEvent, QueuedInput, SteerInput,
};
