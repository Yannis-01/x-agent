//! subagent 插件的契约：子代理派发的领域类型、领域端口、任务运行时端口和服务槽。
//!
//! 这里只回答“派发层对外提供什么”。定义解析、路由、门控、执行、结果汇总与恢复
//! 都由 subagent 插件实现；消费方只依赖本 crate，经 Cordis 服务
//! 引用调用，不依赖插件实现。
//!
//! [`CallerContext`] 与 [`BoxFuture`] 是两份共享执行原语：caller 的可信身份与
//! 对象安全端口的返回形状。子代理与团队插件（`agent-team-contracts` 依赖本 crate）
//! 都从 crate 根引用它们。
//!
//! [`ports`] 声明后台任务运行时的接缝：真正的任务运行时由 `task_jobs` 插件实现，
//! 派发层只按端口登记、推进与结算任务，端口不可用时降级。
//!
//! [`workspace`] 声明隔离工作副本端口：子代理请求隔离时按它建副本、拿路径、收尾；宿主没有这项
//! 能力时按不可用拒绝，不静默退回共享工作目录。
//!
//! 本 crate 只放公共契约：不使用 `std::fs`，不依赖任何插件 crate。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

pub mod error;
pub mod ports;
pub mod services;
pub mod subagent;
pub mod workspace;

pub use error::SubagentError;
pub use ports::{
    CancelOrigin, OutputRef, TaskError, TaskHandle, TaskId, TaskKind, TaskProgress,
    TaskRegistration, TaskRegistrationReceipt, TaskRuntimePort, TaskStatus, TaskTerminalResult,
    TaskTerminalStatus, ToolCallRef,
};
pub use services::{SubagentMetadataService, SubagentService};
pub use subagent::{
    BoxFuture, CallerContext, Subagent, SubagentMetadata, SubagentMetadataLocation,
    SubagentMetadataStore,
};
pub use workspace::{DisabledWorkspace, SubagentWorkspacePort, WorkspaceLease, WorkspaceRelease};
