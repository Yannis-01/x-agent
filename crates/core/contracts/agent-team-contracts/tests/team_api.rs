//! `AgentTeam` 端口的对象安全与桩行为。
//!
//! 协同层把团队端口当作 `Arc<dyn AgentTeam>` 放进服务槽，因此端口的每个方法都必须是
//! 对象安全形式：`BoxFuture` 返回值、借用参数带生命周期、`Self` 不出现在参数或返回
//! 类型里。这里用一个只实现、不改动任何状态的桩把这条约束钉住，并确认没有团队的会话
//! 得到 `Ok(None)` 而不是错误，以及建队结果能经 trait object 取回。

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{
    AgentTeam, CreateMemberRequest, CreateTeamRequest, Identity, LivenessReport, MemberDetail,
    MemberInfo, MemberOperationResult, ModeChangeResult, SendMessageRequest, SendMessageResult,
    SetMemberModesRequest, TeamInfo, TeamSummary,
};
use core_contracts::{AgentId, SessionId};
use std::sync::Arc;
use subagent_contracts::BoxFuture;
use subagent_contracts::CallerContext;

/// 只满足端口形状的桩。
///
/// `created` 有值时 `create_team` 返回它（用于验证端口能把成功结果送出来）；无值时所有
/// 会改动团队的方法统一报告桩未实现。身份与恢复类方法固定返回“没有团队”，因为它们
/// 在无团队时本来就以 `Ok(None)` 表达。
struct Stub {
    /// 建队桩要返回的团队视图；`None` 表示统一报告桩未实现。
    created: Option<TeamInfo>,
}

impl Stub {
    /// 桩对未实现方法的统一错误，载荷说明这是桩而不是真实实现。
    fn unimplemented() -> AgentTeamError {
        AgentTeamError::Internal {
            detail: "stub".into(),
        }
    }
}

impl AgentTeam for Stub {
    fn create_team<'a>(
        &'a self,
        _request: CreateTeamRequest,
    ) -> BoxFuture<'a, Result<TeamInfo, AgentTeamError>> {
        Box::pin(async move { self.created.clone().ok_or_else(Stub::unimplemented) })
    }

    fn disband_team<'a>(
        &'a self,
        _team_name: &'a str,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn create_member<'a>(
        &'a self,
        _request: CreateMemberRequest,
    ) -> BoxFuture<'a, Result<MemberInfo, AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn send_message<'a>(
        &'a self,
        _request: SendMessageRequest,
    ) -> BoxFuture<'a, Result<SendMessageResult, AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn shutdown_member<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _team_name: &'a str,
        _member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn terminate_member<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _team_name: &'a str,
        _member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn list_teams<'a>(
        &'a self,
        _session: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<TeamSummary>, AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn set_member_modes<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _request: SetMemberModesRequest,
    ) -> BoxFuture<'a, Result<ModeChangeResult, AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn get_member_detail<'a>(
        &'a self,
        _team_name: &'a str,
        _member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberDetail, AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn resolve_identity<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentTeamError>> {
        Box::pin(async move { Ok(None) })
    }

    fn restore_team_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<TeamInfo>, AgentTeamError>> {
        Box::pin(async move { Ok(None) })
    }

    fn cleanup_orphan_teams<'a>(
        &'a self,
        _current_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<String>, AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn check_heartbeat<'a>(
        &'a self,
        _team_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentTeamError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }
}

/// 用 tokio 运行时驱动端口返回的即时 Future。
fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Runtime::new()
        .expect("the test runtime must start")
        .block_on(future)
}

#[test]
fn the_port_is_object_safe() {
    let port: Arc<dyn AgentTeam> = Arc::new(Stub { created: None });
    let session = SessionId::from("session-1");
    let request = CreateTeamRequest {
        name: "refactor".into(),
        description: None,
        session_id: session.clone(),
        leader_agent_id: AgentId::from("lead"),
        teammate_mode: None,
        allowed_paths: Vec::new(),
    };

    let created = block_on(port.create_team(request));
    assert!(matches!(created, Err(AgentTeamError::Internal { .. })));

    let disbanded = block_on(port.disband_team("refactor", &session));
    assert!(matches!(disbanded, Err(AgentTeamError::Internal { .. })));

    assert!(matches!(
        block_on(port.list_teams(Some(&session))),
        Err(AgentTeamError::Internal { .. })
    ));
    assert!(matches!(
        block_on(port.get_member_detail("refactor", "explorer")),
        Err(AgentTeamError::Internal { .. })
    ));
    assert!(matches!(
        block_on(port.shutdown_member(&CallerContext::default(), "refactor", "explorer")),
        Err(AgentTeamError::Internal { .. })
    ));
    assert!(matches!(
        block_on(port.terminate_member(&CallerContext::default(), "refactor", "explorer")),
        Err(AgentTeamError::Internal { .. })
    ));
    assert!(matches!(
        block_on(port.check_heartbeat("refactor")),
        Err(AgentTeamError::Internal { .. })
    ));
    assert!(matches!(
        block_on(port.cleanup_orphan_teams(&session)),
        Err(AgentTeamError::Internal { .. })
    ));
}

#[test]
fn the_request_shaped_methods_are_reachable_through_the_port() {
    let port: Arc<dyn AgentTeam> = Arc::new(Stub { created: None });

    let member = block_on(port.create_member(CreateMemberRequest {
        team_name: "refactor".into(),
        member_name: "explorer".into(),
        task_prompt: "map the crate".into(),
        model: None,
        cwd: None,
        force_plan: false,
        permission_mode: None,
        caller: subagent_contracts::CallerContext::default(),
    }));
    assert!(matches!(member, Err(AgentTeamError::Internal { .. })));

    let sent = block_on(port.send_message(SendMessageRequest {
        team_name: "refactor".into(),
        recipient_name: "explorer".into(),
        message: "status?".into(),
        sender_name: None,
        caller: subagent_contracts::CallerContext::default(),
    }));
    assert!(matches!(sent, Err(AgentTeamError::Internal { .. })));

    let modes = block_on(port.set_member_modes(
        &CallerContext::default(),
        SetMemberModesRequest {
            team_name: "refactor".into(),
            changes: Vec::new(),
        },
    ));
    assert!(matches!(modes, Err(AgentTeamError::Internal { .. })));
}

#[test]
fn an_unaffiliated_session_has_no_identity_and_no_team() {
    let port: Arc<dyn AgentTeam> = Arc::new(Stub { created: None });
    let session = SessionId::from("session-1");

    assert!(
        block_on(port.resolve_identity(&session))
            .expect("resolving an identity must not fail")
            .is_none()
    );
    assert!(
        block_on(port.restore_team_context(&session))
            .expect("restoring a team context must not fail")
            .is_none()
    );
}

#[test]
fn create_team_returns_the_team_info_through_the_port() {
    let info = TeamInfo {
        team_id: "team-1".into(),
        name: "refactor".into(),
        description: None,
        leader_agent_id: AgentId::from("lead"),
        leader_session_id: SessionId::from("session-1"),
        member_count: 0,
        revision: 1,
        created_at: chrono::Utc::now(),
    };
    let port: Arc<dyn AgentTeam> = Arc::new(Stub {
        created: Some(info.clone()),
    });

    let created = block_on(port.create_team(CreateTeamRequest {
        name: "refactor".into(),
        description: None,
        session_id: SessionId::from("session-1"),
        leader_agent_id: AgentId::from("lead"),
        teammate_mode: None,
        allowed_paths: Vec::new(),
    }))
    .expect("the happy-path stub must create a team");

    assert_eq!(created, info);
}
