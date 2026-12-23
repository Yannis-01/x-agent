//! 执行形态：一种 [`SubagentForm`](subagent_contracts::subagent::SubagentForm) 一个文件。
//!
//! | 形态 | 实现 | 返回时机 |
//! |---|---|---|
//! | `Sync` | [`sync::SyncExecution`] | 阻塞到子代理终态 |
//! | `Background` | [`background::BackgroundExecution`] | 登记任务后立即返回（任务端口不可用时降级同步） |
//! | `InheritFork` | [`fork::ForkExecution`] | 分叉出子会话、提交运行后立即返回 |
//!
//! 静默（[`DispatchInput::silent`](subagent_contracts::subagent::DispatchInput::silent)）不是形态，
//! 只对异步形态（`Background`、`InheritFork`）有效：两个实现读同一个开关，各自收窄落盘与任务
//! 登记（不写元数据、不写派发台账、不登记任务、不发通知），因此没有第四份实现。同步（`Sync`）
//! 不支持静默：同步请求静默在派发层按 `silent_requires_async` 拒绝。三种形态不受静默影响的步骤
//! （建会话、提交运行、隔离副本）因此只写一遍。

pub mod background;
pub mod fork;
pub mod sync;
