//! 团队上下文静态段：缓存命中的 leader 会话产出附件、序列化后的文本、注销与注册编排。
//!
//! 用例只需要两个替身：附件服务（记录静态段与序列化器）与团队视图（同步快照读缓存、异步求值读
//! 上游）。入口见 `src/team/attachments/team_context.rs` 里的 `#[cfg(test)] #[path]`。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use context_management_contracts::context::context_attachments::{
    Attachment, AttachmentContext, AttachmentSectionHandle, AttachmentSerializeService,
    AttachmentType, CollectType, ContextAttachmentsApi, SessionWriteError,
    StaticAttachmentProvider,
};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::{
    Message, MessageBlock, MessageKind, MessageRole, SessionError,
};
use core_contracts::ModelRef;

use super::super::{register, unregister};
use super::*;
use agent_coordination_contracts::team::{Identity, TeamRole};
use core_contracts::AgentId;

/// 用例里的团队名。
const TEAM: &str = "refactor";
/// leader 会话标识。
const LEADER: &str = "leader-session";
/// 不属于任何团队的会话。
const OTHER: &str = "other-session";

/// 附件服务替身：记录静态段与已注册的序列化器，并可求值。
#[derive(Clone, Default)]
struct FakeAttachments {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<Mutex<FakeState>>,
}

/// 替身的共享状态。
#[derive(Default)]
struct FakeState {
    /// 已注册的序列化器，按注册顺序。
    serializers: Vec<(AttachmentType, Box<dyn AttachmentSerializeService>)>,
    /// 已注册的静态段：编号、名称、求值函数。
    sections: Vec<(u64, String, Arc<StaticAttachmentProvider>)>,
}

impl FakeAttachments {
    /// 构造一个空的替身。
    fn new() -> Self {
        Self::default()
    }

    /// 取一份共享状态；`Mutex` 中毒时沿用内部数据。
    fn locked(state: &Arc<Mutex<FakeState>>) -> std::sync::MutexGuard<'_, FakeState> {
        state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 当前已注册的静态段名。
    fn section_names(&self) -> Vec<String> {
        Self::locked(&self.state)
            .sections
            .iter()
            .map(|(_, name, _)| name.clone())
            .collect()
    }

    /// 当前已注册的序列化器类型，按注册顺序。
    fn serializer_types(&self) -> Vec<AttachmentType> {
        Self::locked(&self.state)
            .serializers
            .iter()
            .map(|(kind, _)| *kind)
            .collect()
    }

    /// 包装成可以传给 `register` 的真实服务句柄。
    fn service(&self) -> ContextAttachmentsService {
        ContextAttachmentsService {
            api: Box::new(self.clone()),
        }
    }
}

impl ContextAttachmentsApi for FakeAttachments {
    fn static_attachments(&self, context: &AttachmentContext) -> Vec<Attachment> {
        Self::locked(&self.state)
            .sections
            .iter()
            .flat_map(|(_, _, provider)| provider(context))
            .collect()
    }

    fn attachment_message(&self, attachment: &Attachment) -> Result<Message, SessionWriteError> {
        let state = Self::locked(&self.state);
        let Some((_, serializer)) = state
            .serializers
            .iter()
            .find(|(registered, _)| *registered == attachment.r#type)
        else {
            return Err(SessionWriteError::SerializationFailed {
                attachment_type: attachment.r#type,
            });
        };
        serializer
            .serialize_attachment(attachment)
            .map_err(Into::into)
    }

    fn register_attachment_serialize_service(
        &self,
        attachment_type: AttachmentType,
        serializer: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        let mut state = Self::locked(&self.state);
        if state
            .serializers
            .iter()
            .any(|(registered, _)| *registered == attachment_type)
        {
            return Err(SessionError::InvalidInput("already registered".to_owned()));
        }
        state.serializers.push((attachment_type, serializer));
        Ok(())
    }

    fn register_static_section(
        &self,
        name: &str,
        get_attachment: Arc<StaticAttachmentProvider>,
    ) -> Result<AttachmentSectionHandle, SessionError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(SessionError::InvalidInput("empty name".to_owned()));
        }
        let mut state = Self::locked(&self.state);
        if state.sections.iter().any(|(_, taken, _)| taken == name) {
            return Err(SessionError::InvalidInput("duplicate name".to_owned()));
        }
        let id = state.sections.len() as u64 + 1;
        state.sections.push((id, name.to_owned(), get_attachment));
        Ok(AttachmentSectionHandle { id })
    }

    fn unregister_static_section(
        &self,
        handle: AttachmentSectionHandle,
    ) -> Result<(), SessionError> {
        Self::locked(&self.state)
            .sections
            .retain(|(id, _, _)| *id != handle.id);
        Ok(())
    }
}

/// 团队视图替身：异步求值读"上游"，同步快照读缓存。
struct FakeSource {
    /// 上游的当前视图：`refresh` 从这里取值。
    upstream: Mutex<HashMap<SessionId, TeamContextAttachment>>,
    /// 静态段读取的缓存。
    cache: Arc<TeamContextCache>,
}

impl FakeSource {
    /// 用一份上游视图构造替身。
    fn new(upstream: Vec<(SessionId, TeamContextAttachment)>) -> Self {
        Self {
            upstream: Mutex::new(upstream.into_iter().collect()),
            cache: Arc::new(TeamContextCache::new()),
        }
    }

    /// 缓存句柄：用例用它 `set`/`clear`/`refresh`。
    fn cache(&self) -> Arc<TeamContextCache> {
        Arc::clone(&self.cache)
    }

    /// 把上游视图改掉（模拟"会话不再是 leader"）。
    fn remove_upstream(&self, session_id: &SessionId) {
        self.upstream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(session_id);
    }
}

impl TeamContextSource for FakeSource {
    fn team_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<TeamContextAttachment>, AgentCoordinationError>> {
        Box::pin(async move {
            Ok(self
                .upstream
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(session_id)
                .cloned())
        })
    }

    fn snapshot(&self, session_id: &SessionId) -> Option<TeamContextAttachment> {
        self.cache.get(session_id)
    }
}

/// 一份可用的载荷：团队名加两行成员（一行有颜色、一行没有）。
fn payload() -> TeamContextAttachment {
    TeamContextAttachment {
        team_name: TEAM.to_owned(),
        member_lines: vec![
            member_line("explorer", Some("#8b5cf6"), MemberStatus::Running),
            member_line("reviewer", None, MemberStatus::Idle),
        ],
    }
}

/// 一次请求的附件上下文。
fn context(session_id: &str) -> AttachmentContext {
    AttachmentContext {
        session_id: SessionId::from(session_id),
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 200_000,
        model: ModelRef {
            provider_id: Some("main".to_owned()),
            model_id: "model-x".to_owned(),
        },
    }
}

#[tokio::test]
async fn the_static_section_yields_one_attachment_for_a_cached_leader_session() {
    let source = FakeSource::new(vec![(SessionId::from(LEADER), payload())]);
    source.cache().set(SessionId::from(LEADER), payload());
    let cache = source.cache();
    let attachments = FakeAttachments::new();
    let service = attachments.service();

    register(&service, Arc::new(source)).expect("the first registration succeeds");

    let emitted = service.api.static_attachments(&context(LEADER));
    assert_eq!(emitted.len(), 1, "one attachment per cached leader session");
    assert_eq!(emitted[0].r#type, AttachmentType::TeamContext);
    let content = emitted[0]
        .content
        .downcast_ref::<TeamContextAttachment>()
        .expect("the payload keeps its concrete type");
    assert_eq!(content, &payload());

    // 没缓存过的会话不产出附件：静态段不该往普通会话里塞一条空消息。
    assert!(
        service.api.static_attachments(&context(OTHER)).is_empty(),
        "a session without a cached team context yields nothing"
    );

    // 缓存被清掉之后也不再产出。
    assert!(cache.clear(&SessionId::from(LEADER)));
    assert!(service.api.static_attachments(&context(LEADER)).is_empty());
}

#[tokio::test]
async fn the_serializer_renders_the_team_and_every_member_line() {
    let source = FakeSource::new(Vec::new());
    let attachments = FakeAttachments::new();
    let service = attachments.service();
    register(&service, Arc::new(source)).expect("the first registration succeeds");

    let attachment = Attachment {
        r#type: AttachmentType::TeamContext,
        content: Arc::new(payload()),
    };
    let message = service
        .api
        .attachment_message(&attachment)
        .expect("the team context serializer is registered");

    assert_eq!(message.role, MessageRole::User);
    assert_eq!(message.kind, MessageKind::Attachment);
    let text = message
        .content
        .iter()
        .map(|block| match block {
            MessageBlock::Text(text) => text.as_str(),
            other => panic!("the team context must be plain text, got {other:?}"),
        })
        .collect::<String>();

    assert!(
        text.starts_with(super::HEADER),
        "the fixed header comes first: {text:?}"
    );
    assert!(text.contains(TEAM), "the team name is present: {text:?}");
    for line in &payload().member_lines {
        assert!(
            text.contains(line.as_str()),
            "every member line is present: {line:?} in {text:?}"
        );
    }
}

#[tokio::test]
async fn a_payload_of_the_wrong_type_is_rejected() {
    let source = FakeSource::new(Vec::new());
    let attachments = FakeAttachments::new();
    let service = attachments.service();
    register(&service, Arc::new(source)).expect("the first registration succeeds");

    let wrong = Attachment {
        r#type: AttachmentType::TeamContext,
        content: Arc::new("not a team context".to_owned()),
    };
    let error = service
        .api
        .attachment_message(&wrong)
        .expect_err("a string payload is not a team context");

    // 契约把序列化器返回的 `InvalidInput` 归为 `Internal`（`SessionWriteError` 的 `From` 实现），
    // 因此这里断言的是"没有静默兜底"，而不是具体的错误文案。
    assert!(
        matches!(error, SessionWriteError::Internal(ref detail) if detail.contains("team context")),
        "the serializer refuses to guess: {error:?}"
    );
}

#[tokio::test]
async fn unregister_removes_the_static_section() {
    let source = FakeSource::new(Vec::new());
    source.cache().set(SessionId::from(LEADER), payload());
    let attachments = FakeAttachments::new();
    let service = attachments.service();

    let handle = register(&service, Arc::new(source)).expect("the first registration succeeds");
    assert_eq!(
        service.api.static_attachments(&context(LEADER)).len(),
        1,
        "the section is live before unregistering"
    );

    unregister(&service, handle);

    assert!(
        attachments.section_names().is_empty(),
        "the section is gone"
    );
    assert!(
        service.api.static_attachments(&context(LEADER)).is_empty(),
        "no attachment is produced after unregistering"
    );
}

#[tokio::test]
async fn a_second_register_while_the_section_is_live_returns_internal() {
    let source = FakeSource::new(Vec::new());
    let attachments = FakeAttachments::new();
    let service = attachments.service();

    register(&service, Arc::new(source)).expect("the first registration succeeds");
    let second = register(&service, Arc::new(FakeSource::new(Vec::new())));

    assert!(
        matches!(second, Err(AgentCoordinationError::Internal { .. })),
        "a second registration while the section is live is refused: {second:?}"
    );
    assert_eq!(
        attachments.section_names(),
        vec![SECTION_NAME.to_owned()],
        "the refused registration does not add a second section"
    );
    assert_eq!(
        attachments.serializer_types(),
        expected_serializers(),
        "the refused registration does not duplicate a serializer either"
    );
}

#[tokio::test]
async fn a_second_generation_re_registers_after_the_serializers_stay_behind() {
    // 契约没有注销序列化服务的接口：第二代 `apply` 必然再登记一次同一批 `AttachmentType`。
    // 这不是错误——静态段在上一代退出时已注销，名字是空的；序列化器的"已注册"只记 DEBUG。
    let attachments = FakeAttachments::new();
    let service = attachments.service();
    let handle = register(&service, Arc::new(FakeSource::new(Vec::new())))
        .expect("the first registration succeeds");
    unregister(&service, handle);

    register(&service, Arc::new(FakeSource::new(Vec::new())))
        .expect("a second generation re-registers without failing over the serializers");

    assert_eq!(
        attachments.section_names(),
        vec![SECTION_NAME.to_owned()],
        "the static section is registered exactly once"
    );
    assert_eq!(
        attachments.serializer_types(),
        expected_serializers(),
        "the duplicate serializer registration is tolerated and does not stack up"
    );
}

/// 一次 `register` 应登记的序列化器：三个团队附件类型各一个。
fn expected_serializers() -> Vec<AttachmentType> {
    vec![
        AttachmentType::TeamContext,
        AttachmentType::TeammateMailbox,
        AttachmentType::TeammateHeartbeatStatus,
    ]
}

#[tokio::test]
async fn refreshing_the_cache_rewrites_and_clears_the_snapshot() {
    let source = FakeSource::new(vec![(SessionId::from(LEADER), payload())]);
    let cache = source.cache();

    cache
        .refresh(&source, &SessionId::from(LEADER))
        .await
        .expect("the source answers the leader session");
    assert_eq!(
        cache.get(&SessionId::from(LEADER)),
        Some(payload()),
        "the refreshed snapshot is cached"
    );

    source.remove_upstream(&SessionId::from(LEADER));
    cache
        .refresh(&source, &SessionId::from(LEADER))
        .await
        .expect("the source answers with nothing");
    assert_eq!(
        cache.get(&SessionId::from(LEADER)),
        None,
        "a session that is no longer a leader loses its cached snapshot"
    );
}

/// 一份 leader 身份的载荷。
fn leader_identity() -> Identity {
    Identity {
        team_id: "team-1".to_owned(),
        team_name: TEAM.to_owned(),
        member_id: "lead".to_owned(),
        member_name: "leader".to_owned(),
        color: None,
        role: TeamRole::Leader,
        member_agent_id: AgentId::from("lead"),
    }
}

#[test]
fn the_leader_identity_cache_holds_positive_and_negative_answers() {
    let cache = TeamContextCache::new();
    let session = SessionId::from(LEADER);

    assert_eq!(
        cache.cached_leader_identity(&session),
        None,
        "nothing is cached before the first lookup"
    );

    // 否定答案也要缓存：普通会话每轮都会反查一次，不缓存就会反复枚举档案。
    cache.set_leader_identity(session.clone(), None);
    assert_eq!(cache.cached_leader_identity(&session), Some(None));

    cache.set_leader_identity(session.clone(), Some(leader_identity()));
    assert_eq!(
        cache.cached_leader_identity(&session),
        Some(Some(leader_identity()))
    );

    cache.forget_leader_identity(&session);
    assert_eq!(cache.cached_leader_identity(&session), None);
}

#[test]
fn clearing_every_snapshot_drops_the_whole_cache() {
    // 代次退出用 clear_all 丢掉整份缓存：一个会话都没留下，下一代才不会读到上一代的名册。
    let cache = TeamContextCache::new();
    cache.set(SessionId::from(LEADER), payload());
    cache.set(SessionId::from(OTHER), payload());
    cache.set_leader_identity(SessionId::from(LEADER), Some(leader_identity()));
    cache.set_leader_identity(SessionId::from(OTHER), None);
    assert!(cache.get(&SessionId::from(LEADER)).is_some());

    cache.clear_all();

    assert_eq!(cache.get(&SessionId::from(LEADER)), None);
    assert_eq!(cache.get(&SessionId::from(OTHER)), None);
    assert_eq!(
        cache.cached_leader_identity(&SessionId::from(LEADER)),
        None,
        "the leader identity cache is dropped with the roster snapshots"
    );
    assert_eq!(cache.cached_leader_identity(&SessionId::from(OTHER)), None);
    // 幂等：再清一次仍然是空的，不会把状态弄坏。
    cache.clear_all();
    assert_eq!(cache.get(&SessionId::from(LEADER)), None);
}

#[tokio::test]
async fn a_member_line_names_the_colour_and_the_status() {
    assert_eq!(
        member_line("explorer", Some("#8b5cf6"), MemberStatus::Running),
        "- explorer (#8b5cf6, running)"
    );
    assert_eq!(
        member_line("reviewer", None, MemberStatus::ShutdownRequested),
        "- reviewer (default, shutdown_requested)"
    );
}
