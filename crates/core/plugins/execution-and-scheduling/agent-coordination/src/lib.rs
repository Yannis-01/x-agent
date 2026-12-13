//! Agent 协同插件：子代理派发与代理团队。
//!
//! 本 crate 发布 `AgentCoordinationService`（`codeagent.agent.coordination`），向上提供两个
//! 领域端口：`Subagent`（派发、终止、恢复、结果汇总）与 `AgentTeam`（建队、成员、邮箱、
//! 生命周期）。派发路由、门控、执行、结果汇总、恢复与团队持久化都在插件内部；消费方只依赖
//! `agent-coordination-contracts`，不依赖本实现。
//!
//! 本 crate 交付：插件身份、配置、上游依赖声明与错误映射，[`subagent::SubagentCoordinator`]
//! 聚合的子代理各层（定义、派发、各执行形态、结果、恢复），[`tools`] 的四个工具定义与执行体
//! （`Agent` 兼派发与团队派生，`TeamCreate`/`TeamDelete`/`SendMessage` 做团队操作），[`team`]
//! 的基础设施（团队目录布局、团队档案层、成员消息箱层、成员身份层、运行位置层、存活判定）、
//! 单轮执行（成员台账、生命周期层）、团队编排（[`team::TeamCoordinator`] 聚合建队、派生、投递、
//! 关闭与终止、解散、查询与回收）、[`http`] 的七条 REST（五条团队 + 两条子代理恢复）与插件装配
//! （[`plugin::AgentCoordinationPlugin`] 的 `apply`：发布服务槽、注册四个工具、团队名册静态段与
//! 七条路由、登记一个有序 defer）。
//!
//! 装配期的任务运行时端口按宿主能力二选一：注册表服务（`TaskJobsService`）被发布时用真实适配器
//! [`ports::TaskJobsRuntime`] 把端口映射到 `task-jobs` 的登记簿，后台请求因此真的被登记；服务缺席时
//! 退回恒不可用的桩 [`ports::DisabledTaskRuntime`]，后台能力整体关闭、后台请求按同步执行，成员推进
//! 只由成员台账承担。
//!
//! 后台任务的结算由后台监控台账承担：受理成功后由它等待运行终态，按报告把任务结算成
//! `Completed`/`Failed`，并把派发记录结算成对应终态；等待出错时按 `Failed` 结算一次。代次退出时
//! 它与成员台账在同一处 defer 里先取消、再 join。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

pub mod admission;
pub mod config;
pub mod context;
mod descriptor;
mod error;
pub mod http;
pub mod plugin;
pub mod ports;
pub mod subagent;
pub mod team;
pub mod tools;

pub use config::{AgentCoordinationConfig, GateSettings};
pub use context::CallerView;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, AgentCoordinationPlugin, Factory};

mod env_access;
