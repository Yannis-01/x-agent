//! agent_coordination 插件的契约：子代理与代理团队的领域类型、领域端口和服务槽。
//!
//! 这里只回答“协同层对外提供什么”。派发路由、门控、执行、结果汇总、恢复和团队
//! 持久化都由 agent_coordination 插件实现；消费方只依赖本 crate，经 Cordis 服务
//! 引用调用，不依赖插件实现。
//!
//! [`ports`] 声明后台任务运行时的接缝：真正的任务运行时由未来的 Task 插件实现，
//! 协同层只按端口登记、推进与结算任务，端口不可用时降级。
//!
//! [`approval`] 声明审批答复的选择、失败与转交端口：协同层不决定 Allow/Deny，只把 leader 的
//! 答复原样交给审批服务，审批服务缺席时按不可用拒绝。
//!
//! [`workspace`] 声明隔离工作副本端口：子代理请求隔离时按它建副本、拿路径、收尾；宿主没有这项
//! 能力时按不可用拒绝，不静默退回共享工作目录。
//!
//! 本 crate 只放公共契约：不使用 `std::fs`，不依赖任何插件 crate。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

pub mod approval;
pub mod error;
pub mod ports;
pub mod services;
pub mod subagent;
pub mod team;
pub mod workspace;

pub use approval::{
    ApprovalChoice, ApprovalReplyError, ApprovalReplyPort, UnavailableApprovalReply,
};
pub use error::AgentCoordinationError;
pub use ports::{
    CancelOrigin, OutputRef, TaskError, TaskHandle, TaskId, TaskKind, TaskProgress,
    TaskRegistration, TaskRegistrationReceipt, TaskRuntimePort, TaskStatus, TaskTerminalResult,
    TaskTerminalStatus, ToolCallRef,
};
pub use services::{AgentCoordinationService, SubagentMetadataService};
pub use subagent::{
    BoxFuture, Subagent, SubagentMetadata, SubagentMetadataLocation, SubagentMetadataStore,
};
pub use team::{
    AgentTeam, CreateMemberRequest, CreateTeamRequest, Identity, LivenessReport, MemberDetail,
    MemberInfo, MemberOperationResult, ModeChangeResult, SendMessageRequest, SendMessageResult,
    SetMemberModesRequest, TeamInfo, TeamManifest, TeamSummary,
};
pub use workspace::{DisabledWorkspace, SubagentWorkspacePort, WorkspaceLease, WorkspaceRelease};
