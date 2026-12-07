//! 权限模块的对外通知事件（权限事件清单）。
//!
//! 事件类型现在定义在共享契约 [`permission_contracts::events`] 中，权限、审批和
//! Agent Runtime 都监听同一个 Rust 类型；这里只保留原有路径的转发，避免调用方改动。

pub use permission_contracts::events::*;
