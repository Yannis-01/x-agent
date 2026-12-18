//! 子代理派发插件：定义解析、门控、执行形态、结果台账与恢复。
//!
//! 本 crate 发布 `SubagentService`（`codeagent.agent.subagent`）与
//! `SubagentMetadataService`（`codeagent.agent.subagent-metadata`），向上提供
//! [`subagent::Subagent`] 领域端口（派发、终止、恢复、结果汇总）。派发路由、门控、
//! 执行形态、结果汇总与恢复都在插件内部；消费方只依赖 `subagent-contracts`，不依赖
//! 本实现。
//!
//! 本 crate 交付：插件身份、配置、上游依赖声明与错误映射，[`subagent::SubagentCoordinator`]
//! 聚合的各层（定义、派发、各执行形态、结果、恢复），[`tools`] 的两个工具定义与执行体
//! （`Agent` 派发子代理，`SendMessage` 给既有子代理投递消息——两者恒注册，不读任何特性
//! 开关），[`http`] 的两条子代理恢复 REST 与插件装配（[`plugin::SubagentPlugin`] 的
//! `apply`：发布两个服务槽、注册两个工具、两条路由、进度监听与权限结论改写，登记一个有序
//! defer）。
//!
//! 权限结论改写（私有模块 `permission`）监听 `permission.evaluate.decision`：后台与两种 fork
//! 在父回合收场后继续运行、没有实时答复方，它们会话里的 `Ask` 因此被改写成拒绝；定义声明了
//! `permissionMode: bubble` 的子代理保留询问，照常冒泡到父会话。判定数据来自在途运行表
//! （[`subagent::SubagentProgress`]），与任务进度共用同一份写入与删除时点。
//!
//! 任务运行时端口只有真实形态：注册表服务（`TaskJobsService`）是必需依赖，装配用
//! [`ports::TaskJobsRuntime`]（来自公共 crate `agent-task-jobs-adapter`）把端口映射到
//! `task-jobs` 的登记簿，后台请求因此真的被登记、结算与终止；宿主没有发布注册表时本
//! 代次停在 `Pending`，派发插件不装配。
//!
//! 后台任务的结算由在途 activation 表承担：受理成功后由它等待运行终态，按报告把任务
//! 结算成 `Completed`/`Failed`，并把派发记录结算成对应终态；等待出错时按 `Failed`
//! 结算一次。代次退出时它在 defer 里先取消、再 join。
//!
//! 拆分备注（2026-12-16）：本 crate 由原 `agent_coordination` 插件的 `subagent/` 子模块
//! 拆出；团队编排在 `agent_team` 插件，两插件之间没有依赖与运行时调用。任务端口的
//! 真实适配器（`TaskJobsRuntime`）由两插件共享，放在 `crates/common/task-jobs-adapter`。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

/// 子代理派发诊断事件的统一日志 target；宿主按它把日志归入 Agent Runtime 的滚动文件。
pub const LOG_TARGET: &str = "codeagent_agent_subagent";

pub mod admission;
pub mod config;
pub mod context;
mod descriptor;
mod error;
pub mod http;
pub mod plugin;
pub mod ports;
pub mod subagent;
pub mod tools;

mod permission;

pub use config::{GateSettings, SubagentConfig};
pub use context::CallerView;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, SubagentPlugin};

mod env_access;

/// 取锁；中毒后沿用内部数据。
///
/// 派发层里加锁保护的只是门控计数、在途 activation 表与进度上报表这类小结构：上一个
/// 持有者恐慌不会让它们停在半个状态，因此没必要把"别人恐慌过"放大成整场取消失败。
/// 从原 `agent_coordination` 的 team 模块随拆分复制而来，两侧各持一份。
pub(crate) fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
