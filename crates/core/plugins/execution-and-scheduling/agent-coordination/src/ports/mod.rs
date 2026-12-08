//! 本 crate 在装配期注入的**本地端口实现**：Task 插件落地之前，任务运行时端口只能是一个恒不可用
//! 的桩。
//!
//! 端口本身属于契约（`agent_coordination_contracts::ports`），本节只放"还没有上游实现"时的替身。
//! 它们不是业务层：没有状态、没有 I/O，方法返回稳定的拒绝值，所以不放在 [`crate::team`] 或
//! [`crate::subagent`] 里。

pub mod task_runtime;

pub use task_runtime::DisabledTaskRuntime;
