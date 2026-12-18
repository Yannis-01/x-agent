//! Agent 团队插件：档案、邮箱、身份、生命周期、关闭、审批、回收与事件。
//!
//! 本 crate 发布 `AgentTeamService`（`codeagent.agent.team`），向上提供
//! [`team::AgentTeam`] 领域端口：建队、成员派生、投递、协商关闭与强制终止、解散、
//! 名册查询与孤儿回收。团队档案与成员消息箱的持久化都在插件内部；消费方只依赖
//! `agent-team-contracts`，不依赖本实现。
//!
//! 本 crate 交付：插件身份、配置（团队档案根目录）、上游依赖声明与错误映射，[`team`]
//! 的基础设施（团队目录布局、团队档案层、成员消息箱层、成员身份层、运行位置层、存活判定）、
//! 单轮执行（成员台账、生命周期层）、团队编排（[`team::TeamCoordinator`] 聚合建队、派生、投递、
//! 关闭与终止、解散、查询与回收）、[`tools`] 的四个工具（`TeamCreate`/`Teammate`/
//! `TeamMessage`/`TeamDelete`，`team.enabled` 打开才注册）、[`http`] 的五条团队 REST、
//! 附件静态段与序列化器，以及插件装配（[`plugin::AgentTeamPlugin`] 的 `apply`：发布服务槽、
//! 按开关注册四个工具、团队名册静态段、两条附件 Mapper、五条路由、会话销毁收尾监听、
//! 启动期孤儿回收，登记一个有序 defer）。
//!
//! 拆分备注（2026-12-16）：本 crate 由原 `agent_coordination` 插件的 `team/` 子模块拆出；
//! 与 `subagent` 插件之间没有依赖与运行时调用。共享的执行原语（调用方身份、任务端口
//! 取值类型）来自 `subagent-contracts`；任务运行时端口的适配器来自公共 crate
//! `agent-task-jobs-adapter`。
//!
//! 任务运行时端口只有真实形态：注册表服务（`TaskJobsService`）是必需依赖，成员每一轮
//! 因此真的被登记、结算与终止；宿主没有发布注册表时本代次停在 `Pending`，团队插件不装配。
//!
//! 代次退出由一个有序 defer 收场：注销工具 → 排空注册 → 取消并 join 成员轮次 → 注销静态段 →
//! 清缓存。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

/// 团队与子代理诊断事件的统一日志 target；宿主按它把日志归入 Agent Runtime 的滚动文件。
pub const LOG_TARGET: &str = "codeagent_agent_team";

pub mod admission;
pub mod config;
pub mod context;
mod descriptor;
mod error;
pub mod http;
pub mod plugin;
pub mod team;
pub mod tools;
pub mod util;

pub use config::AgentTeamConfig;
pub use context::CallerView;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, AgentTeamPlugin, Factory};

mod env_access;
