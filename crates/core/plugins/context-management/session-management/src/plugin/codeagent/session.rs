//! `session` 的 Cordis 适配入口：把 `Session` 绑定进 `SessionService`。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `SessionService::NAME` 解析，不需要依赖本插件。
//!
//! 事件接线：`session-management/session/next/closed` / `session-management/message/created` /
//! `session-management/message/removed` 由 `CordisEventSink` 经 `ctx.emit` 发布，`session-meta` 等订阅方按需回填；
//! `session-management/session/created` / `session-management/session/state-restored` /
//! `session-management/session/next/deleted` 是通知型事件，改用 `ctx.parallel` 分发并在
//! 返回前等待订阅方完成——创建与恢复要等订阅方跑完 SessionStart hook 与创建期写入（例如日期
//! 附件），否则首轮"读修订再追加"会与它们并发抢修订。

use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;

use crate::codeagent::event_envelope::{envelope_for, public_envelope_for};
use crate::codeagent::session::Session;
use crate::codeagent::session::config::SessionConfig;
use crate::codeagent::session::events::SessionEventSink;
use crate::codeagent::transcript::PendingInits;
use crate::storage::{ModelWorkspaceMatch, SqliteStore};
use agent_runtime_contracts::TurnAdmissionScope;
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::BoxFuture;
use context_management_contracts::message_facts_tags;
use context_management_contracts::session::message_notification::events::MessageTextPart;
use context_management_contracts::session::service::message_notification::{
    MessageBodyUpdatedEvent, MessageTextPartEvent,
};
use context_management_contracts::session::service::session_revert::events::MessageRemovedEvent;
use context_management_contracts::session::service::{
    ActiveSessionService, MessageCreatedEvent, SessionClosedEvent, SessionCreatedEvent,
    SessionDeletedEvent, SessionMetaService, SessionService, SessionStateRestoredEvent,
    SessionViewLog, SessionViewLogApi, SessionViewLogService,
};
use context_management_contracts::session::session::{
    MessageCreatedPayload, SessionClosedPayload, SessionCreatedPayload, SessionDeletedPayload,
    SessionStateRestoredPayload,
};
use context_management_contracts::session::session_revert::events::MessageRemovedPayload;
use context_management_contracts::session::{
    Message, MessageBlock, MessageExt, SessionApi, SessionError,
};
use context_management_contracts::transcript::list_facts::TranscriptListFactsService;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{
    Context, Event, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};
use core_contracts::{ModelRouteScope, SessionId};
use core_runtime_services::event_scopes::{
    EventScopeRegistry, EventScopesService, SessionVisibility,
};
use core_runtime_services::http_server::HttpServerService;
use core_runtime_services::llm::SessionModelRoutes;
use core_runtime_services::public_events::PublicEventMappingService;
use model_access_contracts::inference::CoreError;

mod public_events;
mod session_facts;
#[path = "session_http.rs"]
mod session_http;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";

/// `session` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum SessionPluginError {
    #[error("session dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    #[error("session resource registration failed")]
    Resource(#[from] ResourceError),
    #[error("session http endpoint registration failed")]
    Http(#[from] std::io::Error),
    #[error("session plugin setup failed: {0}")]
    Setup(String),
}

/// `session` 插件的 Cordis 入口。
pub struct SessionPlugin;

fn route_unavailable() -> CoreError {
    CoreError::Unavailable {
        code: "MODEL_ROUTE_UNAVAILABLE",
    }
}

fn session_model_route(
    store: &SqliteStore,
    sessions: &Session,
    id: &SessionId,
    admission: TurnAdmissionScope<'_>,
) -> Result<Option<ModelRouteScope>, CoreError> {
    if let Some((scope, _)) = store
        .model_session_scope(id.as_str(), admission)
        .map_err(|_| route_unavailable())?
    {
        return Ok(Some(scope));
    }
    // A device must never turn a foreign durable session into a transcript fallback.
    if matches!(admission, TurnAdmissionScope::Owner(_))
        && store
            .model_session_scope(id.as_str(), TurnAdmissionScope::Launcher)
            .map_err(|_| route_unavailable())?
            .is_some()
    {
        return Err(CoreError::PermissionDenied);
    }

    let workspace = match SessionApi::get_workspace_id(sessions, id) {
        Ok(workspace) => workspace,
        Err(SessionError::NotFound) => return Ok(None),
        Err(_) => return Err(route_unavailable()),
    };
    // 目录型会话（没有 workspace 标识）按当前工作目录匹配工作区：工作区关联在 `cd` 后已
    // 切到新目录，不能再用创建目录把模型路由钉在旧项目上。
    let directory = workspace
        .is_none()
        .then(|| SessionApi::get_cwd(sessions, id).ok())
        .flatten();
    let directory = directory.as_deref().and_then(Path::to_str);
    let owner_scope = match admission {
        TurnAdmissionScope::Owner(owner) => Some(ModelRouteScope::new(owner, None)),
        TurnAdmissionScope::Launcher => None,
    };
    match store
        .model_workspace_scope(
            admission,
            workspace.as_ref().map(|id| id.as_str()),
            directory,
            None,
        )
        .map_err(|_| route_unavailable())?
    {
        ModelWorkspaceMatch::Unique(scope, _) => Ok(Some(scope)),
        ModelWorkspaceMatch::Missing if workspace.is_none() => Ok(owner_scope),
        ModelWorkspaceMatch::Missing | ModelWorkspaceMatch::Ambiguous => {
            Err(CoreError::PermissionDenied)
        }
    }
}

/// 协调会话清理保护与归档互斥。
///
/// 冻结：本服务只承载目录清理保护与归档门禁，禁止继续在这里添加会话查询接口。
/// 会话用量、视图日志等业务查询由契约服务提供（见 [`SessionViewLogService`]）。
pub struct SessionDirectoryLookup(Session);

impl Service for SessionDirectoryLookup {
    const NAME: &'static str = "session-directory-lookup";
}

impl SessionDirectoryLookup {
    /// 后台写者与会话打开共用准入门。清理已开始时，调用方不能再启动作业。
    pub fn protect_from_cleanup(&self, id: &SessionId) -> Option<Box<dyn Send + Sync>> {
        self.0
            .inner
            .archive_gate
            .opening(id)
            .ok()
            .map(|g| Box::new(g) as Box<dyn Send + Sync>)
    }

    pub(super) fn archive_gate(&self) -> crate::codeagent::session_gate::ArchiveGate {
        self.0.inner.archive_gate.clone()
    }
}

struct SessionViewLogProvider(Session);

impl SessionViewLogApi for SessionViewLogProvider {
    fn view_log<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Box<dyn SessionViewLog>, SessionError>> {
        let snapshot = self.0.view_log_snapshot(session_id);
        Box::pin(async move { Ok(Box::new(snapshot?) as Box<dyn SessionViewLog>) })
    }
}

impl Plugin for SessionPlugin {
    type Config = SessionConfig;
    type Input = SessionConfig;
    type PrepareError = Infallible;
    type ApplyError = SessionPluginError;

    fn name(&self) -> &str {
        SessionService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<TranscriptService>()
            .require::<PendingInits>()
            .require::<SessionMetaService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<HttpServerService>()
            .optional::<EventScopesService>()
            .optional::<PublicEventMappingService>()
            .optional::<SqliteStore>()
            .optional::<TranscriptListFactsService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let transcript = ctx.service_snapshot::<TranscriptService>()?;
        let pending = ctx.service_snapshot::<PendingInits>()?;
        let meta = ctx.service_snapshot::<SessionMetaService>()?;
        // 设置服务可选：有它时登记本插件拥有的设置项（`showPreCompactMessages` 等），并按
        // 设置决定 compact 前消息的可见性；缺席时沿用默认值。
        let settings = match (
            ctx.service_snapshot::<ConfigSchemaRegistry>(),
            ctx.service_snapshot::<SettingsProvider>(),
        ) {
            (Ok(registry), Ok(provider)) => {
                crate::codeagent::session::pre_compact::register_fields(&registry).map_err(
                    |error| {
                        SessionPluginError::Setup(format!(
                            "settings schema registration failed: {error:?}"
                        ))
                    },
                )?;
                Some((*provider).clone())
            }
            (
                Err(cordis_plugin_sdk::ServiceLookupError::Missing { .. }),
                Err(cordis_plugin_sdk::ServiceLookupError::Missing { .. }),
            ) => None,
            _ => {
                return Err(SessionPluginError::Setup(
                    "settings registry/provider must be available together".into(),
                ));
            }
        };
        // 会话显示事实（标题、创建时刻、目录、父消息）登记表：发射侧构造信封前取好
        // 写进外层标签，读侧翻译据此补齐 `info`；标题观察器（public_events）共享同一份。
        let facts = session_facts::SessionFactsCache::new();
        // 目录切换同步刷新显示事实里的目录，关闭 / 删除通知据此带上当前目录。
        session_facts::observe_cwd_changes(&ctx, Arc::clone(&facts)).map_err(|error| {
            SessionPluginError::Setup(format!("cwd facts observer registration failed: {error:?}"))
        })?;
        let session = Session::new(
            Arc::clone(&transcript),
            meta,
            Arc::new(CordisEventSink {
                ctx: ctx.context().clone(),
                scopes: ctx
                    .get::<EventScopesService>()
                    .ok()
                    .and_then(|service| service.call(|service, _| service.0.clone()).ok()),
                facts: Arc::clone(&facts),
            }),
            config.clone(),
            (*pending).clone(),
        )
        .with_list_facts(ctx.service_snapshot::<TranscriptListFactsService>().ok());
        session.cleanup_swap_root();

        ctx.provide(Arc::new(SessionDirectoryLookup(session.clone())))?;
        ctx.provide(Arc::new(SessionViewLogService {
            api: Box::new(SessionViewLogProvider(session.clone())),
        }))?;
        let route_sessions = session.clone();
        let route_store = ctx.get::<SqliteStore>().ok();
        ctx.provide(Arc::new(SessionModelRoutes(Arc::new(
            move |id, admission| match &route_store {
                Some(store) => store
                    .call(|store, _| session_model_route(store, &route_sessions, id, admission))
                    .map_err(|_| route_unavailable())?,
                None => Ok(None),
            },
        ))))?;
        let active = Arc::new(ActiveSessionService::default());
        ctx.provide(Arc::clone(&active))?;
        let local_session = session.clone();
        let sessions = Arc::new(SessionService {
            api: Box::new(session),
        });
        // 传输适配器在场时先登记本插件会话与上下文事件的公开投影，再开放会话入口；
        // 适配器缺席不影响会话服务。
        if let Ok(registry) = ctx.service_snapshot::<PublicEventMappingService>() {
            public_events::register(&ctx, &registry, Arc::clone(&facts))?;
        }
        // HTTP 服务可选：没有它时插件只提供会话服务。
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx)?;
            // `session_http` 由上级模块 `plugin::codeagent` 统一声明（会话回退也要复用它的会话投影）。
            session_http::register(
                &ctx,
                &registrar,
                Arc::clone(&sessions),
                local_session,
                Arc::clone(&active),
                Arc::clone(&transcript),
                settings,
                ctx.context().root(),
            )?;
        } else {
            // 宿主没有提供 HTTP 服务：插件照常激活，但一个端点都没注册。
            agent_telemetry::event!(Info, "session_http_endpoints_not_registered");
            tracing::info!(
                target: LOG_TARGET,
                plugin_name = SessionService::NAME,
                error.type = "service_unavailable",
                "session_http_endpoints_not_registered"
            );
        }
        ctx.provide(sessions)?;
        Ok(())
    }
}

/// 把 `Session` 的生命周期事件转发到 Cordis 事件总线；订阅方失败只记 warn，不外溢到会话层。
struct CordisEventSink {
    ctx: Context,
    scopes: Option<Arc<dyn EventScopeRegistry>>,
    /// 跨事件的会话显示事实；信封外层标签从这里取。
    facts: Arc<session_facts::SessionFactsCache>,
}

impl CordisEventSink {
    fn emit<E: Event>(&self, payload: E::Args) {
        if let Err(error) = self.ctx.emit::<E>(payload) {
            agent_telemetry::event!(Warn, "session_event_emit_failed");
            tracing::warn!(
                target: LOG_TARGET,
                event = E::NAME,
                error = %error,
                "session_event_emit_failed"
            );
        }
    }
}

impl SessionEventSink for CordisEventSink {
    fn bind_scope(
        &self,
        session: &str,
        workspace: &std::path::Path,
        generation: u64,
        disable_persistence: bool,
    ) -> Result<(), String> {
        if let Some(scopes) = &self.scopes {
            // 不落盘的会话只存在于进程内：绑定声明为静默，公开出口因此不写日志、不推送。
            let visibility = if disable_persistence {
                SessionVisibility::Silent
            } else {
                SessionVisibility::Public
            };
            // 把业务实际工作目录交给宿主，SSE 不负责反查会话和建立 Namespace。
            scopes.bind_session(
                session,
                &workspace.to_string_lossy(),
                generation,
                visibility,
            )?;
        }
        Ok(())
    }
    fn release_scope(&self, session: &str, generation: u64) {
        if let Some(scopes) = &self.scopes {
            scopes.release_session(session, generation);
        }
    }
    fn created<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionCreatedPayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // 创建通知要等全部订阅方完成：它们可能在创建返回前跑 rollout hook、写会话消息
            // （例如日期附件）；不等会让首轮"读修订再追加"与这些写入并发抢修订。
            // 订阅方失败只记 warn，不外溢到创建结果。
            let envelope = public_envelope_for::<SessionCreatedEvent, _>(session_id, payload);
            // 登记显示事实（目录、创建时刻、请求标题），供之后的关闭/删除通知带出。
            session_facts::record_created(&self.facts, &envelope);
            if let Err(error) = self.ctx.parallel::<SessionCreatedEvent>(envelope).await {
                agent_telemetry::event!(Warn, "session_event_emit_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    event = SessionCreatedEvent::NAME,
                    error = %error,
                    "session_event_emit_failed"
                );
            }
        })
    }

    fn state_restored<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionStateRestoredPayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // 恢复通知同样要等全部订阅方完成：它们在恢复返回前重放状态、跑 SessionStart hook。
            // 订阅方失败只记 warn，不外溢到恢复结果。恢复不产生对外通知，信封保持对内可见。
            let envelope = envelope_for::<SessionStateRestoredEvent, _>(session_id, payload);
            session_facts::record_restored(&self.facts, &envelope);
            if let Err(error) = self
                .ctx
                .parallel::<SessionStateRestoredEvent>(envelope)
                .await
            {
                agent_telemetry::event!(Warn, "session_event_emit_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    event = SessionStateRestoredEvent::NAME,
                    error = %error,
                    "session_event_emit_failed"
                );
            }
        })
    }

    fn closed(&self, session_id: &SessionId, payload: SessionClosedPayload) {
        // 关闭后会话不再可用：对外沿用 `session.deleted`（读侧翻译），兼容既有客户端。
        // 状态依赖的显示事实（目录、创建时刻、标题）在构造信封前取好写进外层标签。
        let envelope = public_envelope_for::<SessionClosedEvent, _>(session_id, payload)
            .with_tags(session_facts::session_display_tags(&self.facts, session_id));
        // 保留显示缓存供紧接着的 session/next/deleted 使用，不改变业务 Scope 绑定。
        self.facts.close(session_id.as_str());
        self.emit::<SessionClosedEvent>(envelope);
    }

    fn message_created(&self, session_id: &SessionId, payload: MessageCreatedPayload) {
        // 客户端按 parentID 把助手消息归到一轮：父消息是开始这一轮的用户输入或工具结果。
        // 请求组装期写进会话的附件和扩展消息（日期、上一轮用量、技能清单等）属于同一次
        // 请求，不改变归属——把它们记成父消息会让客户端把回复归到附件上，那一轮就被判成
        // 没有回答。
        let parent_id = matches!(payload.message, Message::Assistant(_))
            .then(|| self.facts.parent_for_assistant(session_id.as_str()))
            .flatten();
        let mut tags = std::collections::BTreeMap::new();
        if let Some(parent) = &parent_id {
            tags.insert(
                message_facts_tags::PARENT_MESSAGE_ID.to_owned(),
                parent.clone(),
            );
        }
        if matches!(payload.message, Message::User(_) | Message::Tool(_)) {
            self.facts
                .note_user_message(session_id.as_str(), &payload.message.head().id.0);
        }
        self.emit::<MessageCreatedEvent>(
            public_envelope_for::<MessageCreatedEvent, _>(session_id, payload.clone())
                .with_tags(tags.clone()),
        );
        // 伴生事件：会话写入产生的 `message.updated`（同一消息结构、同一父消息事实）。
        self.emit::<MessageBodyUpdatedEvent>(
            public_envelope_for::<MessageBodyUpdatedEvent, _>(session_id, payload.clone())
                .with_tags(tags),
        );
        // 伴生事件：用户输入没有模型增量，仅补发可持久化的用户正文；片段标识与历史查询一致。
        if matches!(payload.message, Message::User(_)) {
            let head = payload.message.head();
            if head.is_persist
                && head
                    .meta
                    .get("isCompactSummary")
                    .and_then(serde_json::Value::as_bool)
                    != Some(true)
            {
                for (index, block) in payload.message.blocks().iter().enumerate() {
                    if let MessageBlock::Text { text } = block {
                        self.emit::<MessageTextPartEvent>(public_envelope_for::<
                            MessageTextPartEvent,
                            _,
                        >(
                            session_id,
                            MessageTextPart {
                                message_id: payload.message_id.clone(),
                                index,
                                text: text.clone(),
                            },
                        ));
                    }
                }
            }
        }
    }

    fn message_removed(&self, session_id: &SessionId, payload: MessageRemovedPayload) {
        self.emit::<MessageRemovedEvent>(public_envelope_for::<MessageRemovedEvent, _>(
            session_id, payload,
        ));
    }

    fn deleted<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionDeletedPayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // 通知型事件没有决策：等全部订阅方执行完成再返回删除结果；失败只记 warn。
            // 删除通知构造完再丢弃显示缓存；真实 Scope 释放仍由业务负责。
            self.facts.remove(session_id.as_str());
            if let Err(error) = self
                .ctx
                .parallel::<SessionDeletedEvent>(public_envelope_for::<SessionDeletedEvent, _>(
                    session_id, payload,
                ))
                .await
            {
                agent_telemetry::event!(Warn, "session_event_emit_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    event = SessionDeletedEvent::NAME,
                    error = %error,
                    "session_event_emit_failed"
                );
            }
        })
    }
}
