//! Worker/WASM Host 的协议对象和生命周期控制。
//!
//! 协议字段与生命周期实现拆分到独立模块，保持根模块继续导出原有 API。

mod controller;
mod fault;
mod health_profile;
mod native_plugin;
mod protocol;
pub mod remote;
pub mod rpc;

pub use controller::*;
pub use fault::{WorkerFault, WorkerFaultCode, WorkerFaultObservation, WorkerFaultOrigin};
pub use native_plugin::{WorkerHostPlugin, WorkerHostService};
pub use protocol::*;

// 测试模块独立保存，避免把运行时代码与回归用例混在同一文件。
#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;
