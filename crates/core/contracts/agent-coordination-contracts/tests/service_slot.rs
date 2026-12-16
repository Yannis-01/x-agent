//! `AgentCoordinationService` 服务槽的注册名与装配形状。
//!
//! 槽名是 Cordis 目录里的稳定标识，消费方按它取服务引用，因此必须钉死；槽只持有
//! 领域端口，装配时不解释端口行为，所以用桩即可验证它接受 `Arc<dyn Subagent>` 与
//! `Arc<dyn AgentTeam>`。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::AgentCoordinationService;
use agent_coordination_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, DispatchResult, RecoveryCandidate,
    RecoveryPipelineResult, ResumeResult, Subagent, SubagentMessageResult, SubagentResult,
    SubagentTask, TerminateResult,
};
use agent_coordination_contracts::team::{
    AgentTeam, CreateMemberRequest, CreateTeamRequest, Identity, LivenessReport, MemberDetail,
    MemberInfo, MemberOperationResult, ModeChangeResult, SendMessageRequest, SendMessageResult,
    SetMemberModesRequest, TeamInfo, TeamSummary,
};
use cordis_rs::Service;
use core_contracts::{AgentId, SessionId};
use std::sync::Arc;

/// 只用于装配服务槽的桩：任何端口调用都报告桩未实现。
struct SlotStub;

impl SlotStub {
    /// 桩的统一错误，载荷说明这是桩而不是真实实现。
    fn unimplemented() -> AgentCoordinationError {
        AgentCoordinationError::Internal {
            detail: "stub".into(),
        }
    }
}

impl Subagent for SlotStub {
    fn dispatch<'a>(
        &'a self,
        _input: DispatchInput,
        _caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn terminate<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminateResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn resume_stopped<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn send_message<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<SubagentMessageResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn query_recovery_candidates<'a>(
        &'a self,
        _parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn batch_recover<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn get_subagent_result<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn wait_subagents<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_ids: &'a [AgentId],
        _timeout: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn list_subagents<'a>(
        &'a self,
        _parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }
}

/// 只用于装配服务槽的团队桩：身份与恢复返回“没有团队”，其余方法报告桩未实现。
struct SlotTeamStub;

impl AgentTeam for SlotTeamStub {
    fn create_team<'a>(
        &'a self,
        _request: CreateTeamRequest,
    ) -> BoxFuture<'a, Result<TeamInfo, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn disband_team<'a>(
        &'a self,
        _team_name: &'a str,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn create_member<'a>(
        &'a self,
        _request: CreateMemberRequest,
    ) -> BoxFuture<'a, Result<MemberInfo, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn send_message<'a>(
        &'a self,
        _request: SendMessageRequest,
    ) -> BoxFuture<'a, Result<SendMessageResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn shutdown_member<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _team_name: &'a str,
        _member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn terminate_member<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _team_name: &'a str,
        _member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn list_teams<'a>(
        &'a self,
        _session: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<TeamSummary>, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn set_member_modes<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _request: SetMemberModesRequest,
    ) -> BoxFuture<'a, Result<ModeChangeResult, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn get_member_detail<'a>(
        &'a self,
        _team_name: &'a str,
        _member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberDetail, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn resolve_identity<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentCoordinationError>> {
        Box::pin(async { Ok(None) })
    }

    fn restore_team_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<TeamInfo>, AgentCoordinationError>> {
        Box::pin(async { Ok(None) })
    }

    fn cleanup_orphan_teams<'a>(
        &'a self,
        _current_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<String>, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }

    fn check_heartbeat<'a>(
        &'a self,
        _team_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentCoordinationError>> {
        Box::pin(async { Err(SlotStub::unimplemented()) })
    }
}

#[test]
fn the_slot_is_registered_under_the_coordination_service_name() {
    assert_eq!(
        AgentCoordinationService::NAME,
        "codeagent.agent.coordination"
    );
}

#[test]
fn the_slot_is_assembled_from_both_ports() {
    let subagent: Arc<dyn Subagent> = Arc::new(SlotStub);
    let team: Arc<dyn AgentTeam> = Arc::new(SlotTeamStub);

    let service = AgentCoordinationService {
        subagent: subagent.clone(),
        team: team.clone(),
    };

    assert!(Arc::ptr_eq(&service.subagent, &subagent));
    assert!(Arc::ptr_eq(&service.team, &team));
}

#[test]
fn the_slot_holds_both_ports() {
    fn assert_service<S: cordis_rs::Service>() {}
    assert_service::<AgentCoordinationService>();
    let _: fn(Arc<dyn Subagent>, Arc<dyn AgentTeam>) -> AgentCoordinationService =
        |subagent, team| AgentCoordinationService { subagent, team };
}
