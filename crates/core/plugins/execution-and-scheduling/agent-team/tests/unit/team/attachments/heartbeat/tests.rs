//! 存活状态 Mapper：`ContextAssembly` 时把成员的阶段与存活观测追加为
//! `teammate_heartbeat_status` 附件；团队不存在或没有身份时静默跳过。
//!
//! 用例只需要两个替身：身份层（按会话给固定身份）与存活巡检（按固定列表回答
//! `check_heartbeat`）。入口见 `src/team/attachments/heartbeat.rs` 里的 `#[cfg(test)] #[path]`。

use std::collections::HashMap;
use std::sync::Mutex;

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{Identity, LivenessReport, MemberPhase, TeamRole};
use context_management_contracts::QuerySource;
use context_management_contracts::context::context_attachments::attachment_subtype;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase,
};
use context_management_contracts::session::PartKind;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
use core_contracts::structured_model::{AdapterMessage, MessageContent, Role};
use core_contracts::{AgentId, CancellationToken, ModelRef, SessionId, TurnId};
use serde_json::json;
use subagent_contracts::BoxFuture;

use super::*;

/// 用例里的团队名。
const TEAM: &str = "refactor";
/// 有团队身份的会话标识。
const SESSION: &str = "leader-session";
/// 不属于任何团队的会话标识。
const OTHER: &str = "other-session";

/// 身份替身：按会话返回固定身份，未登记的会话返回 `None`。
struct FakeIdentity {
    /// 会话 → 身份。
    identities: HashMap<SessionId, Identity>,
}

impl FakeIdentity {
    /// 用一份会话 → 身份表构造替身。
    fn new(identities: Vec<(SessionId, Identity)>) -> Self {
        Self {
            identities: identities.into_iter().collect(),
        }
    }
}

impl IdentitySource for FakeIdentity {
    /// 见 [`IdentitySource::resolve_identity`]：只查表，不碰档案与元数据。
    fn resolve_identity<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentTeamError>> {
        Box::pin(async move { Ok(self.identities.get(session_id).cloned()) })
    }
}

/// 存活巡检替身：按固定列表或固定错误回答 `check_heartbeat`，并记下团队名。
struct FakeTeam {
    /// 报告列表。
    reports: Vec<LivenessReport>,
    /// 错误（`Some` 时优先于列表）。
    error: Option<AgentTeamError>,
    /// 调用记录。
    calls: Mutex<Vec<String>>,
}

impl FakeTeam {
    /// 用一份报告列表构造替身。
    fn with_reports(reports: Vec<LivenessReport>) -> Self {
        Self {
            reports,
            error: None,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// 用一次失败构造替身。
    fn failing(error: AgentTeamError) -> Self {
        Self {
            reports: Vec::new(),
            error: Some(error),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// 取调用记录；`Mutex` 中毒时沿用内部数据。
    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl HeartbeatSource for FakeTeam {
    /// 见 [`HeartbeatSource::check_heartbeat`]：记录团队名后返回固定列表或固定错误。
    fn check_heartbeat<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentTeamError>> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(team_name.to_owned());
        Box::pin(async move {
            match &self.error {
                Some(error) => Err(error.clone()),
                None => Ok(self.reports.clone()),
            }
        })
    }
}

/// 成员身份的固定内容。
fn identity() -> Identity {
    Identity {
        team_id: "team-1".to_owned(),
        team_name: TEAM.to_owned(),
        member_id: "leader-1".to_owned(),
        member_name: "lead".to_owned(),
        color: None,
        role: TeamRole::Leader,
        member_agent_id: AgentId::from("agent-lead"),
    }
}

/// 一条存活观测。
fn report(
    member_name: &str,
    phase: MemberPhase,
    alive: bool,
    stale_for_ms: Option<u64>,
) -> LivenessReport {
    LivenessReport {
        member_name: member_name.to_owned(),
        phase,
        alive,
        stale_for_ms,
    }
}

/// 一次收集的载荷；附件累加器为空。
fn payload(session: &str, phase: AttachmentCollectPhase) -> AttachmentCollectPayload {
    AttachmentCollectPayload {
        session_id: SessionId::from(session),
        query_source: QuerySource("main".to_owned()),
        model: ModelRef {
            provider_id: Some("main".to_owned()),
            model_id: "model-x".to_owned(),
        },
        messages: Vec::new(),
        cancellation: CancellationToken::new(),
        phase,
        attachments: Vec::new(),
    }
}

/// `ContextAssembly` 时机。
fn context_assembly() -> AttachmentCollectPhase {
    AttachmentCollectPhase::ContextAssembly {
        context_window: 200_000,
        max_input: 180_000,
        max_output: 8_000,
    }
}

/// 从模型消息里取出纯文本；出现非文本内容即断言失败。
fn text_of(message: &AdapterMessage) -> &str {
    match &message.content {
        MessageContent::Text(text) => text,
        other => panic!("a team attachment must be plain text, got {other:?}"),
    }
}

#[tokio::test]
async fn reports_become_exactly_one_attachment() {
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let reports = vec![
        report("explorer", MemberPhase::ToolRunning, true, None),
        report("reviewer", MemberPhase::Idle, false, Some(90_000)),
    ];
    let team = FakeTeam::with_reports(reports.clone());
    let mut payload = payload(SESSION, context_assembly());

    let cache = HeartbeatStateCache::default();
    collect(&identity, &team, &cache, &mut payload)
        .await
        .expect("the identity and the team answer");

    assert_eq!(
        payload.attachments.len(),
        1,
        "a non-empty report list yields exactly one attachment"
    );
    assert_eq!(
        payload.attachments[0].subtype,
        attachment_subtype::TEAMMATE_HEARTBEAT_STATUS
    );
    // 附件只保存渲染好的文本：界面上显示为文本片段，模型消息由序列化服务从它得到。
    assert_eq!(
        payload.attachments[0].content,
        json!(render_text(&TeammateHeartbeatAttachment {
            team_name: TEAM.to_owned(),
            reports,
        })),
        "the attachment carries the rendered heartbeat status and nothing else"
    );
    assert_eq!(payload.attachments[0].part_kind, Some(PartKind::Text));
    assert_eq!(
        team.calls(),
        vec![TEAM.to_owned()],
        "the heartbeat is checked for the resolved team"
    );
}

#[tokio::test]
async fn an_empty_report_list_yields_nothing() {
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let team = FakeTeam::with_reports(Vec::new());
    let mut payload = payload(SESSION, context_assembly());

    let cache = HeartbeatStateCache::default();
    collect(&identity, &team, &cache, &mut payload)
        .await
        .expect("a team without members is not an error");

    assert!(
        payload.attachments.is_empty(),
        "an empty report list must not produce an empty attachment message"
    );
}

#[tokio::test]
async fn a_session_without_team_identity_yields_nothing() {
    let identity = FakeIdentity::new(Vec::new());
    let team = FakeTeam::with_reports(vec![report("explorer", MemberPhase::Idle, true, None)]);
    let mut payload = payload(OTHER, context_assembly());

    let cache = HeartbeatStateCache::default();
    collect(&identity, &team, &cache, &mut payload)
        .await
        .expect("no team identity is not an error");

    assert!(
        payload.attachments.is_empty(),
        "a session outside every team gets no heartbeat attachment"
    );
    assert!(
        team.calls().is_empty(),
        "the team is not inspected without an identity"
    );
}

#[tokio::test]
async fn a_team_that_no_longer_exists_is_silent() {
    // 身份反查之后团队被解散：`check_heartbeat` 返回 `TeamNotFound`，这是预期内的竞态。
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let team = FakeTeam::failing(AgentTeamError::TeamNotFound {
        team_name: TEAM.to_owned(),
    });
    let mut payload = payload(SESSION, context_assembly());

    let cache = HeartbeatStateCache::default();
    collect(&identity, &team, &cache, &mut payload)
        .await
        .expect("a team that disappeared between two calls is not an error");

    assert!(
        payload.attachments.is_empty(),
        "nothing is injected for a team that no longer exists"
    );
}

#[tokio::test]
async fn another_phase_is_ignored() {
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let team = FakeTeam::with_reports(vec![report("explorer", MemberPhase::Idle, true, None)]);
    let mut payload = payload(
        SESSION,
        AttachmentCollectPhase::TurnStart {
            turn_id: TurnId::from("turn-1"),
        },
    );

    let cache = HeartbeatStateCache::default();
    collect(&identity, &team, &cache, &mut payload)
        .await
        .expect("the wrong phase is skipped, not an error");

    assert!(
        payload.attachments.is_empty(),
        "the heartbeat is only injected at ContextAssembly"
    );
    assert!(
        team.calls().is_empty(),
        "no heartbeat check happens outside ContextAssembly"
    );
}

#[tokio::test]
async fn a_runtime_failure_is_reported_to_the_mapper() {
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let team = FakeTeam::failing(AgentTeamError::Runtime {
        detail: "the runtime status could not be read".to_owned(),
    });
    let mut payload = payload(SESSION, context_assembly());

    let cache = HeartbeatStateCache::default();
    let error = collect(&identity, &team, &cache, &mut payload)
        .await
        .expect_err("a real runtime failure is not hidden as 'no members'");

    assert!(
        matches!(error, AgentTeamError::Runtime { .. }),
        "the runtime failure keeps its family: {error:?}"
    );
    assert!(payload.attachments.is_empty());
}

#[tokio::test]
async fn the_serializer_sends_every_report_as_one_user_text_message() {
    let attachment = AttachmentMessage::text(
        attachment_subtype::TEAMMATE_HEARTBEAT_STATUS,
        render_text(&TeammateHeartbeatAttachment {
            team_name: TEAM.to_owned(),
            reports: vec![
                report("explorer", MemberPhase::ToolRunning, true, None),
                report("reviewer", MemberPhase::Idle, false, Some(90_000)),
            ],
        }),
    );

    let message = serializer()
        .serialize_attachment(&attachment)
        .expect("the heartbeat text is sent to the model");
    assert_eq!(message.role, Role::User);
    let text = text_of(&message);

    assert!(
        text.starts_with(HEADER),
        "the fixed header comes first: {text:?}"
    );
    assert!(text.contains(TEAM), "the team name is present: {text:?}");
    assert!(
        text.contains("explorer") && text.contains("tool_running"),
        "the running member and its phase are present: {text:?}"
    );
    assert!(
        text.contains("reviewer") && text.contains("idle") && text.contains("90000 ms"),
        "the stale member and its lag are present: {text:?}"
    );
}

#[tokio::test]
async fn unchanged_reports_are_not_reappended() {
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let cache = HeartbeatStateCache::default();
    let reports = vec![report("explorer", MemberPhase::Querying, true, Some(1_000))];
    let team = FakeTeam::with_reports(reports);

    let mut first = payload(SESSION, context_assembly());
    collect(&identity, &team, &cache, &mut first)
        .await
        .expect("the first collection succeeds");
    assert_eq!(first.attachments.len(), 1, "the first status is appended");

    let mut second = payload(SESSION, context_assembly());
    collect(&identity, &team, &cache, &mut second)
        .await
        .expect("the second collection succeeds");
    assert!(
        second.attachments.is_empty(),
        "an unchanged status must not be appended again"
    );

    // stale_for_ms 的数值变化不算状态变化；只有跨阈值（None <-> Some）才算。
    let aged = FakeTeam::with_reports(vec![report(
        "explorer",
        MemberPhase::Querying,
        true,
        Some(9_000),
    )]);
    let mut third = payload(SESSION, context_assembly());
    collect(&identity, &aged, &cache, &mut third)
        .await
        .expect("the aged collection succeeds");
    assert!(
        third.attachments.is_empty(),
        "a growing stale duration alone must not append"
    );

    let changed = FakeTeam::with_reports(vec![report(
        "explorer",
        MemberPhase::ToolRunning,
        true,
        Some(9_000),
    )]);
    let mut fourth = payload(SESSION, context_assembly());
    collect(&identity, &changed, &cache, &mut fourth)
        .await
        .expect("the changed collection succeeds");
    assert_eq!(
        fourth.attachments.len(),
        1,
        "a phase change appends the new status"
    );
}

#[tokio::test]
async fn content_that_is_not_text_produces_no_model_message() {
    let attachment = AttachmentMessage::new(
        attachment_subtype::TEAMMATE_HEARTBEAT_STATUS,
        json!({"reports": []}),
    );

    let message = serializer().serialize_attachment(&attachment);

    // 序列化服务不猜测：内容不是渲染好的文本时转换失败，附件留在请求之外。
    assert!(
        message.is_err(),
        "the serializer refuses to guess: {message:?}"
    );
}
