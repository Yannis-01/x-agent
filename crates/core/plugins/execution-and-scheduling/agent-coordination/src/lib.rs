//! Agent 协同插件：子代理派发与代理团队。
//!
//! 本 crate 发布 `AgentCoordinationService`（`codeagent.agent.coordination`），向上提供两个
//! 领域端口：`Subagent`（派发、终止、恢复、结果汇总）与 `AgentTeam`（建队、成员、邮箱、
//! 生命周期）。派发路由、门控、执行、结果汇总、恢复与团队持久化都在插件内部；消费方只依赖
//! `agent-coordination-contracts`，不依赖本实现。
//!
//! 本 crate 交付：插件身份、配置、上游依赖声明与错误映射，[`subagent::SubagentCoordinator`]
//! 聚合的子代理五层（定义、派发、三种执行、结果、恢复），[`tools`] 的四个工具定义与执行体
//! （`Agent` 兼派发与团队派生，`TeamCreate`/`TeamDelete`/`SendMessage` 做团队操作），[`team`]
//! 的基础设施（团队目录布局、团队档案层、成员消息箱层、成员身份层、运行位置层、存活判定）、
//! 单轮执行（成员台账、生命周期层）、团队编排（[`team::TeamCoordinator`] 聚合建队、派生、投递、
//! 关闭与终止、解散、查询与回收）与插件装配（[`plugin::AgentCoordinationPlugin`] 的 `apply`：
//! 发布服务槽、注册四个工具与团队名册静态段、登记一个有序 defer）。
//!
//! 装配期的任务运行时端口是一个恒不可用的桩（[`ports::DisabledTaskRuntime`]）：Task 插件落地
//! 之前，后台能力整体关闭，后台请求按同步执行，成员推进只由成员台账承担。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod admission;
pub mod config;
pub mod context;
mod descriptor;
mod error;
pub mod plugin;
pub mod ports;
pub mod subagent;
pub mod team;
pub mod tools;

pub use config::{AgentCoordinationConfig, GateSettings};
pub use context::CallerView;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, AgentCoordinationPlugin, Factory};
