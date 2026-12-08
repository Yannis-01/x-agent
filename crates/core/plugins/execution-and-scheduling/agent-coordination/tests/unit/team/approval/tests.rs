//! 审批桥接层的契约级行为：`member@team` 身份、未知会话与标识不匹配的拒绝、答复的原样转交与
//! 失败映射。
//!
//! 这些用例只需要两个替身（身份层与审批答复端口），因此用最小的手写实现；端到端装配见
//! `tests/support/`。入口见 `src/team/approval.rs` 里的 `#[cfg(test)] #[path]`。

use std::sync::{Arc, Mutex};

use agent_coordination_contracts::team::{Identity, MembershipPointer, TeamRole};

use super::*;

/// 身份层替身：恒定返回一份脚本化身份（或"没有身份"）。
struct StubIdentity {
    /// 反查结果；`None` 表示这个会话不属于任何团队。
    identity: Option<Identity>,
}

impl IdentityResolver for StubIdentity {
    /// 返回脚本化的身份；不读会话标识。
    fn resolve<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentCoordinationError>> {
        Box::pin(async move { Ok(self.identity.clone()) })
    }

    /// 审批桥接不写指针；被调用即说明实现越界。
    fn bind<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _pointer: MembershipPointer,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        unreachable!("the approval bridge never writes a membership pointer")
    }

    /// 审批桥接不删指针；被调用即说明实现越界。
    fn unbind<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        unreachable!("the approval bridge never deletes a membership pointer")
    }
}

/// 审批答复端口替身：记录每一次转交，并按脚本返回成功或错误。
struct StubReply {
    /// 已转交的 `(request_id, choice)`，按调用顺序。
    calls: Mutex<Vec<(String, ApprovalChoice)>>,
    /// 脚本化的失败；`None` 表示转交成功。
    error: Option<ApprovalReplyError>,
}

impl StubReply {
    /// 构造一个按给定结果答复的替身。
    fn new(error: Option<ApprovalReplyError>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            error,
        }
    }

    /// 按调用顺序返回已转交的答复。
    fn calls(&self) -> Vec<(String, ApprovalChoice)> {
        self.calls.lock().unwrap().clone()
    }
}

impl ApprovalReplyPort for StubReply {
    /// 记录这次转交并按脚本返回。
    fn reply(&self, request_id: &str, choice: ApprovalChoice) -> Result<(), ApprovalReplyError> {
        self.calls
            .lock()
            .unwrap()
            .push((request_id.to_owned(), choice));
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
}

/// 成员会话标识：与成员代理标识相同。
const SESSION: &str = "member-1";
/// 成员的代理标识。
const AGENT: &str = "member-1";
/// 用例里的团队名。
const TEAM: &str = "refactor";
/// 用例里的成员名。
const MEMBER: &str = "explorer";

/// 一份成员身份：标识、名字与颜色取固定值。
fn member_identity() -> Identity {
    Identity {
        team_id: format!("team-id-{TEAM}"),
        team_name: TEAM.to_owned(),
        member_id: "member-id-explorer".to_owned(),
        member_name: MEMBER.to_owned(),
        color: Some("blue".to_owned()),
        role: TeamRole::Member,
        member_agent_id: AgentId::from(AGENT),
    }
}

/// 用给定身份层与答复端口构造桥接层。
fn bridge(
    identity: Option<Identity>,
    error: Option<ApprovalReplyError>,
) -> (ApprovalBridgeLayer, Arc<StubReply>) {
    let reply = Arc::new(StubReply::new(error));
    let identity = Arc::new(StubIdentity { identity });
    (ApprovalBridgeLayer::new(identity, reply.clone()), reply)
}

#[tokio::test]
async fn the_ask_identity_is_member_at_team() {
    let (bridge, _) = bridge(Some(member_identity()), None);

    let identity = bridge
        .resolve_ask_identity(&SessionId::from(SESSION), &AgentId::from(AGENT))
        .await
        .expect("a team member has an ask identity");

    assert_eq!(identity.id, "explorer@refactor");
    assert_eq!(identity.name, MEMBER);
    assert_eq!(identity.color.as_deref(), Some("blue"));
}

#[tokio::test]
async fn an_unknown_session_has_no_ask_identity() {
    let (bridge, _) = bridge(None, None);

    let error = bridge
        .resolve_ask_identity(&SessionId::from(SESSION), &AgentId::from(AGENT))
        .await
        .expect_err("a session outside any team has no ask identity");

    assert!(
        matches!(error, AgentCoordinationError::AgentNotFound { ref agent_id } if agent_id == AGENT),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_agent_id_mismatch_has_no_ask_identity() {
    let (bridge, _) = bridge(Some(member_identity()), None);

    let error = bridge
        .resolve_ask_identity(&SessionId::from(SESSION), &AgentId::from("someone-else"))
        .await
        .expect_err("a caller that names another agent is rejected");

    assert!(
        matches!(error, AgentCoordinationError::AgentNotFound { ref agent_id }
            if agent_id == "someone-else"),
        "the rejected identifier is the one the caller claimed: {error:?}"
    );
}

#[tokio::test]
async fn a_reply_delegates_the_exact_choice_to_the_port() {
    let (bridge, reply) = bridge(Some(member_identity()), None);

    for choice in [
        ApprovalChoice::Once,
        ApprovalChoice::Always,
        ApprovalChoice::Reject,
    ] {
        bridge
            .reply_ask("request-1", choice)
            .await
            .expect("the port accepts the reply");
    }

    assert_eq!(
        reply.calls(),
        vec![
            ("request-1".to_owned(), ApprovalChoice::Once),
            ("request-1".to_owned(), ApprovalChoice::Always),
            ("request-1".to_owned(), ApprovalChoice::Reject),
        ],
        "the bridge forwards exactly what the caller chose, once per call"
    );
}

#[tokio::test]
async fn replying_without_the_approval_service_reports_it_unavailable() {
    let (bridge, _) = bridge(None, Some(ApprovalReplyError::Unavailable));

    let error = bridge
        .reply_ask("request-1", ApprovalChoice::Once)
        .await
        .expect_err("an absent approval service refuses the reply");

    assert!(
        matches!(error, AgentCoordinationError::ApprovalUnavailable),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_missing_request_is_a_fixed_internal_failure() {
    let (bridge, _) = bridge(
        None,
        Some(ApprovalReplyError::NotFound {
            request_id: "request-1".to_owned(),
        }),
    );

    let error = bridge
        .reply_ask("request-1", ApprovalChoice::Once)
        .await
        .expect_err("an unknown request is not forwarded as a success");

    assert!(
        matches!(error, AgentCoordinationError::Internal { ref detail }
            if detail == "the approval request was not found"),
        "{error:?}"
    );
    assert!(
        !error.to_string().contains("request-1"),
        "the fixed sentence does not echo the request id: {error}"
    );
}

#[tokio::test]
async fn a_concurrent_change_is_a_fixed_internal_failure() {
    let (bridge, _) = bridge(None, Some(ApprovalReplyError::Conflict));

    let error = bridge
        .reply_ask("request-1", ApprovalChoice::Once)
        .await
        .expect_err("a concurrently handled request is reported, not retried");

    assert!(
        matches!(error, AgentCoordinationError::Internal { ref detail }
            if detail == "the approval request changed concurrently"),
        "{error:?}"
    );
    assert!(
        !error.to_string().contains("request-1"),
        "the fixed sentence does not echo any identifier: {error}"
    );
}

#[tokio::test]
async fn a_rejected_reply_is_a_fixed_internal_failure() {
    let (bridge, _) = bridge(
        None,
        Some(ApprovalReplyError::InvalidInput {
            detail: "the choice does not match the card".to_owned(),
        }),
    );

    let error = bridge
        .reply_ask("request-1", ApprovalChoice::Always)
        .await
        .expect_err("the approval service rejects the reply");

    assert!(
        matches!(error, AgentCoordinationError::Internal { ref detail }
            if detail == "the approval reply was rejected"),
        "the bridge does not copy the approval service's validation rules: {error:?}"
    );
    assert!(
        !error
            .to_string()
            .contains("the choice does not match the card"),
        "the upstream reason is not echoed: {error}"
    );
}
