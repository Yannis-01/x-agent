//! 团队上下文静态段：缓存命中的 leader 会话产出附件、附件文本进入模型请求、注销与注册编排。
//!
//! 用例只需要两个替身：附件服务（记录静态段与序列化服务）与团队视图（同步快照读缓存、异步求值读
//! 上游）。入口见 `src/team/attachments/team_context.rs` 里的 `#[cfg(test)] #[path]`。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use context_management_contracts::context::context_attachments::attachment_subtype;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentContext, AttachmentSectionHandle,
    AttachmentSerializeService, CollectType, ContextAttachmentsApi, StaticAttachmentProvider,
};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::{
    AttachmentMessage, AttachmentMessageExt, MessageHead, MessageHeadExt, PartKind, SessionError,
};
use core_contracts::ModelRef;
use core_contracts::structured_model::{AdapterMessage, MessageContent, Role};
use serde_json::json;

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

/// 附件服务替身：记录静态段与已注册的序列化服务，并可求值。
#[derive(Clone, Default)]
struct FakeAttachments {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<Mutex<FakeState>>,
}

/// 替身的共享状态。
#[derive(Default)]
struct FakeState {
    /// 已注册的序列化服务（提供方类型，服务），按注册顺序。
    serializers: Vec<(String, Box<dyn AttachmentSerializeService>)>,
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

    /// 当前已注册的序列化服务对应的提供方类型，按注册顺序。
    fn serializer_subtypes(&self) -> Vec<String> {
        Self::locked(&self.state)
            .serializers
            .iter()
            .map(|(subtype, _)| subtype.clone())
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
    /// 替身不派发收集 waterfall：没有订阅方时累加器里的附件原样返回。
    fn collect_attachments<'a>(
        &'a self,
        payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Result<Vec<AttachmentMessage>, SessionError>> {
        Box::pin(async move { Ok(payload.attachments) })
    }

    /// 按注册顺序对每个静态段求值并汇总；某一段求值失败时原样返回它的错误。
    fn static_attachments(
        &self,
        context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, SessionError> {
        let state = Self::locked(&self.state);
        let mut attachments = Vec::new();
        for (_, _, provider) in &state.sections {
            attachments.extend(provider(context)?);
        }
        Ok(attachments)
    }

    /// 按附件的提供方类型找已注册的序列化服务并转换；没有登记的服务时按契约返回
    /// `SessionError::InvalidInput`，转换失败时返回序列化服务给出的错误。
    fn serialize_attachment(
        &self,
        _session_id: &SessionId,
        message: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let state = Self::locked(&self.state);
        state
            .serializers
            .iter()
            .find(|(registered, _)| registered == &message.subtype)
            .ok_or_else(|| {
                SessionError::InvalidInput(format!(
                    "no serializer registered for attachment subtype {:?}",
                    message.subtype
                ))
            })
            .and_then(|(_, serializer)| serializer.serialize_attachment(message))
    }

    fn register_attachment_serialize_service(
        &self,
        subtype: &str,
        serializer: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        let mut state = Self::locked(&self.state);
        if state
            .serializers
            .iter()
            .any(|(registered, _)| registered == subtype)
        {
            return Err(SessionError::InvalidInput("already registered".to_owned()));
        }
        state.serializers.push((subtype.to_owned(), serializer));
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

/// 把一条收集到的附件包成附件消息，交给附件服务转换。
fn message(attachment: &AttachmentMessage) -> AttachmentMessage {
    AttachmentMessage {
        head: MessageHead::new(),
        subtype: attachment.subtype.clone(),
        content: attachment.content.clone(),
        part_kind: attachment.part_kind,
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

    let emitted = service
        .api
        .static_attachments(&context(LEADER))
        .expect("every registered section evaluates");
    assert_eq!(emitted.len(), 1, "one attachment per cached leader session");
    assert_eq!(emitted[0].subtype, attachment_subtype::TEAM_CONTEXT);
    // 附件只保存渲染好的名册文本：界面上显示为文本片段，模型消息由序列化服务从它得到。
    assert_eq!(emitted[0].part_kind, Some(PartKind::Text));
    assert_eq!(
        emitted[0].content,
        json!(render_text(&payload())),
        "the attachment carries the rendered roster and nothing else"
    );

    // 没缓存过的会话不产出附件：静态段不该往普通会话里塞一条空消息。
    assert!(
        service
            .api
            .static_attachments(&context(OTHER))
            .expect("every registered section evaluates")
            .is_empty(),
        "a session without a cached team context yields nothing"
    );

    // 缓存被清掉之后也不再产出。
    assert!(cache.clear(&SessionId::from(LEADER)));
    assert!(
        service
            .api
            .static_attachments(&context(LEADER))
            .expect("every registered section evaluates")
            .is_empty()
    );
}

#[tokio::test]
async fn the_serializer_sends_the_roster_text_as_one_user_message() {
    let source = FakeSource::new(Vec::new());
    source.cache().set(SessionId::from(LEADER), payload());
    let attachments = FakeAttachments::new();
    let service = attachments.service();
    register(&service, Arc::new(source)).expect("the first registration succeeds");

    let emitted = service
        .api
        .static_attachments(&context(LEADER))
        .expect("every registered section evaluates");
    let model_message = service
        .api
        .serialize_attachment(&SessionId::from(LEADER), &message(&emitted[0]))
        .expect("the team context serializer is registered");

    assert_eq!(model_message.role, Role::User);
    let MessageContent::Text(text) = &model_message.content else {
        panic!(
            "the team context must be plain text, got {:?}",
            model_message.content
        )
    };
    let text = text.as_str();

    assert!(
        text.starts_with(HEADER),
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
async fn content_that_is_not_text_produces_no_model_message() {
    let source = FakeSource::new(Vec::new());
    let attachments = FakeAttachments::new();
    let service = attachments.service();
    register(&service, Arc::new(source)).expect("the first registration succeeds");

    let attachment = AttachmentMessage::new(
        attachment_subtype::TEAM_CONTEXT,
        json!({"team": "not rendered text"}),
    );
    let message = service
        .api
        .serialize_attachment(&SessionId::from(LEADER), &message(&attachment));

    // 序列化服务不猜测：内容不是名册文本时转换失败，附件留在请求之外。
    assert!(
        message.is_err(),
        "the serializer refuses to guess: {message:?}"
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
        service
            .api
            .static_attachments(&context(LEADER))
            .expect("every registered section evaluates")
            .len(),
        1,
        "the section is live before unregistering"
    );

    unregister(&service, handle);

    assert!(
        attachments.section_names().is_empty(),
        "the section is gone"
    );
    assert!(
        service
            .api
            .static_attachments(&context(LEADER))
            .expect("every registered section evaluates")
            .is_empty(),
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
        attachments.serializer_subtypes(),
        expected_serializers(),
        "the refused registration does not duplicate a serializer either"
    );
}

#[tokio::test]
async fn a_second_generation_re_registers_after_the_serializers_stay_behind() {
    // 契约没有注销序列化服务的接口：第二代 `apply` 必然再登记一次同一批提供方类型。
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
        attachments.serializer_subtypes(),
        expected_serializers(),
        "the duplicate serializer registration is tolerated and does not stack up"
    );
}

/// 一次 `register` 应登记的序列化服务：三个团队附件的提供方类型各一个。
fn expected_serializers() -> Vec<String> {
    vec![
        attachment_subtype::TEAM_CONTEXT.to_owned(),
        attachment_subtype::TEAMMATE_MAILBOX.to_owned(),
        attachment_subtype::TEAMMATE_HEARTBEAT_STATUS.to_owned(),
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
