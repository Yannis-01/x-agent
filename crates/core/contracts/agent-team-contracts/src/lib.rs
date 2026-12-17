//! agent_team 插件的契约：团队的领域类型、领域端口、审批答复端口和服务槽。
//!
//! 这里只回答“团队层对外提供什么”。档案、邮箱、身份、生命周期、关闭、审批与回收
//! 都由 agent_team 插件实现；消费方只依赖本 crate，经 Cordis 服务
//! 引用调用，不依赖插件实现。
//!
//! 共享执行原语（调用方身份 [`subagent_contracts::CallerContext`]、对象安全端口的
//! [`subagent_contracts::BoxFuture`]）与任务端口的取值类型（
//! [`subagent_contracts::ports::TaskId`] 等）来自 `subagent-contracts`：团队与派发
//! 两侧共用同一套形状，依赖方向唯一（本 crate → subagent-contracts）。
//!
//! [`approval`] 声明审批答复的选择、失败与转交端口：团队层不决定 Allow/Deny，只把
//! leader 的答复原样交给审批服务，审批服务缺席时按不可用拒绝。
//!
//! 本 crate 只放公共契约：不使用 `std::fs`，不依赖任何插件 crate。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

pub mod approval;
pub mod error;
pub mod services;
pub mod team;

pub use approval::{
    ApprovalChoice, ApprovalReplyError, ApprovalReplyPort, UnavailableApprovalReply,
};
pub use error::AgentTeamError;
pub use services::AgentTeamService;
pub use team::{
    AgentTeam, CreateMemberRequest, CreateTeamRequest, Identity, LivenessReport, MemberDetail,
    MemberInfo, MemberOperationResult, ModeChangeResult, SendMessageRequest, SendMessageResult,
    SetMemberModesRequest, TeamInfo, TeamManifest, TeamSummary,
};
