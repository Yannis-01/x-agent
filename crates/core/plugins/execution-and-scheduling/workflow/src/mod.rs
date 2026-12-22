//! Workflow 子系统：把编排固化成一段受约束的纯 JavaScript 脚本。
//!
//! 目录按原子能力划分：
//! - [`contract`](workflow::contract)：静态合同校验；
//! - [`discovery`](workflow::discovery)：脚本发现；
//! - [`execution`](workflow::execution)：Boa 沙箱、原语、配额、Schema 与嵌套执行；
//! - [`runs`](workflow::runs)：运行状态、归档、快照、受理、进度、控制与续跑；
//! - [`api`](workflow::api)：服务门面、`Workflow` 工具、REST 路由与查询视图；
//! - [`adapters`](workflow::adapters)：任务槽与子代理槽适配器；
//! - [`layout`](workflow::layout) / [`gate`](workflow::gate)：工作区布局与放行门控。
//!
//! 与 `goal` 模块并列挂在 `codeagent-plugin-execution-plans` crate 下：
//! 源码在 `execution-and-scheduling/workflow/`，不是独立 crate。

pub mod adapters;
pub mod api;
pub mod builtin;
pub mod contract;
pub mod discovery;
pub mod execution;
pub mod gate;
pub mod layout;
pub mod plugin;
pub mod runs;
