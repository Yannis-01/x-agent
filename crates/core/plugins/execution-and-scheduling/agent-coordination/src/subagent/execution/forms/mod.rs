//! 执行形态：一种 [`SubagentForm`](agent_coordination_contracts::subagent::SubagentForm) 一个文件。
//!
//! | 形态 | 实现 | 返回时机 |
//! |---|---|---|
//! | `Sync` | [`sync::SyncExecution`] | 阻塞到子代理终态 |
//! | `Background` | [`background::BackgroundExecution`] | 登记任务后立即返回（任务端口不可用时降级同步） |
//! | `InheritFork` | [`fork::ForkExecution`] | 分叉出子会话、提交运行后立即返回 |
//! | `SilentFork` | `fork::ForkExecution` | 同上，但不写盘、不登记任务、只留内存记录 |
//!
//! 两种 fork 共用同一副骨架，差异（能力检查、是否持久化、收场归属）收在
//! [`fork`] 的 `ForkPolicy` 里：分开写两份实现迟早会在“哪一步先做、失败时迁回哪个键”上分叉。

pub mod background;
pub mod fork;
pub mod sync;
