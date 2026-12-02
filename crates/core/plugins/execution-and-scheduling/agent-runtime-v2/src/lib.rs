//! Agent Runtime V2 的公开入口，导出对话调度、Loop 工厂与 Cordis 生命周期接口。
mod descriptor;
pub mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
pub mod delegates;
pub use delegates::SharedModel;
pub mod loop_runtime;
pub use loop_runtime::DefaultLoopFactory;
pub mod runtime;
pub use runtime::{AgentHandle, AgentRuntime, InMemorySession};
pub mod v1;
