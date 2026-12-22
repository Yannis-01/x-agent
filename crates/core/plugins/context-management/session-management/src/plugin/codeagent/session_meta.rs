//! `session-meta` 的 Cordis 适配入口：把 `SessionMeta` 绑定进 `SessionMetaService`，把
//! `MetaEventPort` 映射到 Cordis 事件总线。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖（转录）→ `apply` 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `SessionMetaService::NAME` 解析，不需要依赖本插件。
//!
//! 订阅约定（供业务领域插件遵循）：
//! - `pre/session-meta-change` 是 waterfall：用 `Listener::mapper` 订阅（返回改写后的载荷即
//!   `Modify`，返回 `Err(CallbackError::new(reason))` 视为拦截），或用 `Listener::around`
//!   短路返回 `Ok(MetaChangeDecision::Reject { .. })`；
//! - `session-management/session-meta/create`（载荷带创建会话的请求参数）/ `session-management/session/created` / `session-management/session/state-restored` /
//!   `session-management/session/next/closed` /
//!   `post/session-meta-change` / `session-management/session-meta/resume` 是内部通知：用 `Listener::new` 订阅；
//! - `post/session/get` 是 waterfall：会话对象里由元数据支撑的字段（`firstPrompt` /
//!   `customTitle` / `gitBranch`）由本插件在此补齐，会话端点不解析任何元数据键；
//! - 对外公共通知只有 `session/updated`（`SessionMetaUpdatedEvent`），由本插件在事件耐久
//!   提交并刷新 projection-cache 之后发布一次；领域插件不再各自发送公共 `session/updated`。

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex};

use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::session_meta::{
    SessionMetaChangePostEvent, SessionMetaChangePreEvent, SessionMetaCreateEvent,
    SessionMetaResumeEvent, SessionMetaService, SessionMetaUpdatedEvent,
};
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionDeletedEvent, SessionInfoGetEvent,
    SessionStateRestoredEvent,
};
use context_management_contracts::session::session::{
    ParentType, SessionClosedPayload, SessionCreatedPayload, SessionDeletedPayload,
    SessionStateRestoredPayload,
};
use context_management_contracts::session::session_meta::{
    MetaChangeAppliedPayload, MetaChangeDecision, MetaChangePayload, MetaCreatePayload,
    MetaResumePayload, SessionMetaUpdatedPayload,
};
use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{
    Context, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
    Service,
};
use core_contracts::SessionId;

use crate::codeagent::event_envelope::{envelope_for, public_envelope_for, unpack};
use crate::codeagent::session_meta::config::SessionMetaConfig;
use crate::codeagent::session_meta::events::MetaEventPort;
use crate::codeagent::session_meta::session_meta::SessionMeta;
use crate::codeagent::session_meta::store::SqliteMetaStore;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_meta";

/// `session-meta` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum SessionMetaPluginError {
    #[error("session-meta store unavailable: {0}")]
    Store(String),
    #[error("session-meta resource registration failed")]
    Resource(#[from] ResourceError),
    #[error("session-meta task failed")]
    Join(#[from] tokio::task::JoinError),
    #[error("session-meta dependency unavailable")]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
}

/// `session-meta` 插件的 Cordis 入口。
pub struct SessionMetaPlugin;

impl Plugin for SessionMetaPlugin {
    type Config = SessionMetaConfig;
    type Input = SessionMetaConfig;
    type PrepareError = Infallible;
    type ApplyError = SessionMetaPluginError;

    fn name(&self) -> &str {
        SessionMetaService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<TranscriptService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let transcript = ctx.service_snapshot::<TranscriptService>()?;
        let path = config.resolve_db_path();
        let store = tokio::task::spawn_blocking(move || SqliteMetaStore::open(&path))
            .await
            .map_err(SessionMetaPluginError::Join)?
            .map_err(SessionMetaPluginError::Store)?;
        // 会话事实索引：创建/恢复事件写入目录与父子关系，`session/updated` 信封构造前取出
        // 写进外层标签，读侧翻译 `info` 时带出（对内只在元数据插件这一代次内使用）。
        let facts = Arc::new(SessionFactsIndex::default());
        let meta = SessionMeta::new(
            transcript,
            Arc::new(store),
            Arc::new(CordisMetaEvents {
                ctx: ctx.context().clone(),
                facts: Arc::clone(&facts),
            }),
        );

        let created = meta.clone();
        let created_facts = Arc::clone(&facts);
        ctx.on(Listener::<SessionCreatedEvent>::new(
            move |_ctx, envelope: EventEnvelope<SessionCreatedPayload>| {
                let meta = created.clone();
                let facts = Arc::clone(&created_facts);
                async move {
                    facts.record_created(&envelope);
                    meta.on_session_created(&envelope.session_id(), envelope.properties.params)
                        .await;
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))?;
        let restored = meta.clone();
        let restored_facts = Arc::clone(&facts);
        ctx.on(Listener::<SessionStateRestoredEvent>::new(
            move |_ctx, envelope: EventEnvelope<SessionStateRestoredPayload>| {
                let meta = restored.clone();
                let facts = Arc::clone(&restored_facts);
                async move {
                    facts.record_restored(&envelope);
                    meta.on_state_restored(&envelope.session_id()).await;
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))?;
        // 目录切换同步刷新目录事实：metadata 更新事件在构造信封前读取目录标签，必须和切换
        // 完成后的当前目录一致；观察者同步落表，避免异步尾延迟让这次切换之后的写事件仍带旧目录。
        let cwd_facts = Arc::clone(&facts);
        ctx.on(Listener::<SessionCwdChangeEvent>::observer_sync(
            move |_ctx, envelope: EventEnvelope<SessionCwdChangePayload>| {
                cwd_facts.record_directory(
                    &envelope.session_id(),
                    envelope.properties.directory.as_path(),
                );
                Ok(())
            },
        )
        .options(ListenerOptions::global()))?;
        // 会话关闭 / 删除后丢弃事实索引条目；未打开的会话删除只发 deleted。
        let closed_facts = Arc::clone(&facts);
        ctx.on(Listener::<SessionClosedEvent>::observer(
            move |_ctx, envelope: EventEnvelope<SessionClosedPayload>| {
                let (session_id, _) = unpack(envelope);
                let facts = Arc::clone(&closed_facts);
                async move {
                    facts.remove(&session_id);
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))?;
        let deleted_facts = Arc::clone(&facts);
        ctx.on(Listener::<SessionDeletedEvent>::observer(
            move |_ctx, envelope: EventEnvelope<SessionDeletedPayload>| {
                let (session_id, _) = unpack(envelope);
                let facts = Arc::clone(&deleted_facts);
                async move {
                    facts.remove(&session_id);
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))?;
        // 会话对象的元数据支撑字段：会话端点在返回前派发 `post/session/get`，这里从 session-meta
        // 读取内部快照并补齐 `firstPrompt` / `customTitle` / `gitBranch`。字段表与取值口径在
        // `codeagent::session_meta::session_info`。
        let info_meta = meta.clone();
        ctx.on(Listener::<SessionInfoGetEvent>::around(
            move |_ctx, mut body: serde_json::Value, next| {
                let info_meta = info_meta.clone();
                Box::pin(async move {
                    if let Some(id) = body.get("id").and_then(serde_json::Value::as_str) {
                        let session_id = SessionId::from(id.to_owned());
                        if let Ok(snapshot) = info_meta.snapshot(&session_id).await {
                            let metadata =
                                crate::codeagent::session_meta::flatten_by_name(snapshot);
                            crate::codeagent::session_meta::session_info::fill_session_info(
                                &mut body, &metadata,
                            );
                        }
                    }
                    next.run(body).await
                })
            },
        )
        .options(ListenerOptions::global()))?;
        ctx.provide(Arc::new(SessionMetaService {
            lifecycle: Box::new(meta.clone()),
            api: Box::new(meta),
        }))?;
        Ok(())
    }
}

/// 把 `MetaEventPort` 映射到 `session-management/session-meta/*`、`pre|post/session-meta-change`
/// 内部 hook 与公共 `session-management/session/updated`。
struct CordisMetaEvents {
    ctx: Context,
    /// 会话事实索引：`updated` 信封构造前取出目录、创建时刻与父子关系写进外层标签。
    facts: Arc<SessionFactsIndex>,
}

/// 本代次内的会话公开事实：目录、创建时刻与父子关系。
///
/// 来源是会话创建/恢复事件（与旧公开投影闭包维护的登记表同源同值）；`session/updated`
/// 增量需要这些事实补齐 `info`，发布方在构造信封前取好写进外层标签，读侧翻译时带出。
#[derive(Default)]
struct SessionFactsIndex(Mutex<HashMap<SessionId, SessionFactsEntry>>);

/// 单个会话的事实条目。
#[derive(Clone, Debug, Default)]
struct SessionFactsEntry {
    /// 会话登记的工作目录。
    directory: String,
    /// 创建时刻，Unix 毫秒；恢复的会话取转录记录的时间，缺失时取登记时刻。
    created_at_ms: u64,
    /// 父会话；`None` 是普通主会话。
    parent_session_id: Option<String>,
    /// 父子关系形态的序列化取值；未知时为 `None`。
    parent_type: Option<String>,
}

impl SessionFactsIndex {
    /// 创建事件登记事实：目录与父子关系取载荷，创建时刻取登记时刻。
    fn record_created(&self, envelope: &EventEnvelope<SessionCreatedPayload>) {
        let payload = &envelope.properties;
        self.insert(
            envelope.session_id(),
            SessionFactsEntry {
                directory: payload.cwd.to_string_lossy().into_owned(),
                created_at_ms: now_ms(),
                parent_session_id: payload
                    .parent_session_id
                    .as_ref()
                    .map(|parent| parent.as_str().to_owned()),
                parent_type: parent_type_text(Some(payload.parent_type)),
            },
        );
    }

    /// 恢复事件登记事实：创建时刻取转录记录，缺失时取登记时刻。
    fn record_restored(&self, envelope: &EventEnvelope<SessionStateRestoredPayload>) {
        let payload = &envelope.properties;
        self.insert(
            envelope.session_id(),
            SessionFactsEntry {
                directory: payload.cwd.to_string_lossy().into_owned(),
                created_at_ms: payload
                    .created_at
                    .filter(|created_at| *created_at > 0)
                    .unwrap_or_else(now_ms),
                parent_session_id: payload
                    .parent_session_id
                    .as_ref()
                    .map(|parent| parent.as_str().to_owned()),
                parent_type: parent_type_text(payload.parent_type),
            },
        );
    }

    fn insert(&self, session_id: SessionId, entry: SessionFactsEntry) {
        self.with(|sessions| sessions.insert(session_id, entry));
    }

    /// 目录切换：只更新已登记会话的目录，创建时刻与父子关系保持不变。
    fn record_directory(&self, session_id: &SessionId, directory: &Path) {
        let directory = directory.to_string_lossy().into_owned();
        self.with(|sessions| {
            if let Some(entry) = sessions.get_mut(session_id) {
                entry.directory = directory;
            }
        });
    }

    /// 会话关闭或删除：丢弃该会话的事实条目。
    fn remove(&self, session_id: &SessionId) {
        self.with(|sessions| {
            sessions.remove(session_id);
        });
    }

    /// 组装会话事实标签；会话没有登记过时返回空表（信封不带目录，读侧跳过这条增量）。
    fn tags(&self, session_id: &SessionId) -> BTreeMap<String, String> {
        self.with(|sessions| {
            sessions.get(session_id).map(|entry| {
                context_management_contracts::build_session_facts_tags(
                    Some(entry.directory.as_str()),
                    Some(entry.created_at_ms),
                    entry.parent_session_id.as_deref(),
                    entry.parent_type.as_deref(),
                )
            })
        })
        .unwrap_or_default()
    }

    fn with<R>(&self, read: impl FnOnce(&mut HashMap<SessionId, SessionFactsEntry>) -> R) -> R {
        read(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

/// 父子关系形态的序列化取值（与载荷上 `ParentType` 的 serde 形态一致）。
fn parent_type_text(parent_type: Option<ParentType>) -> Option<String> {
    parent_type.and_then(|parent_type| {
        serde_json::to_value(parent_type)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
    })
}

/// 当前时刻，Unix 毫秒。
fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

impl CordisMetaEvents {
    fn emit<E: Event>(&self, payload: E::Args) {
        if let Err(_publish) = self.ctx.emit::<E>(payload) {
            agent_telemetry::event!(Warn, "session_meta_event_emit_failed");
            tracing::warn!(
                target: LOG_TARGET,
                event = E::NAME,
                "error.type" = "publish",
                "session_meta_event_emit_failed"
            );
        }
    }
}

impl MetaEventPort for CordisMetaEvents {
    fn change_pre<'a>(&'a self, payload: MetaChangePayload) -> BoxFuture<'a, MetaChangeDecision> {
        Box::pin(async move {
            let original = payload.value.clone();
            let session_id = payload.session_id.clone();
            // waterfall 的终值只能由 terminal 之外的回调改写；这里把 terminal 收到的最终载荷
            // 带出来，与原始值比较后决定 `Modify` 还是 `Allow`。
            let final_args = Arc::new(Mutex::new(None::<MetaChangePayload>));
            let slot = final_args.clone();
            let terminal_session_id = session_id.clone();
            let result = self
                .ctx
                .waterfall::<SessionMetaChangePreEvent, _, _>(
                    payload,
                    move |args: MetaChangePayload| {
                        let slot = slot.clone();
                        let session_id = terminal_session_id.clone();
                        async move {
                            // 中毒时终值丢失，hook 的改写退化为 `Allow`；锁已放掉（未取到）后再记。
                            match slot.lock() {
                                Ok(mut slot) => *slot = Some(args),
                                Err(_) => {
                                    agent_telemetry::event!(
                                        Warn,
                                        "session_meta_change_override_lost",
                                        session_id = &session_id,
                                    );
                                    tracing::warn!(
                                        target: LOG_TARGET,
                                        session_id = %session_id,
                                        "error.type" = "poisoned",
                                        "session_meta_change_override_lost"
                                    );
                                }
                            }
                            Ok(MetaChangeDecision::Allow)
                        }
                    },
                )
                .await;
            match result {
                Ok(MetaChangeDecision::Allow) => {
                    let final_payload = match final_args.lock() {
                        Ok(mut slot) => slot.take(),
                        Err(_) => {
                            // 同上：终值槽中毒后拿不到终值，本次改写按 `Allow` 处理。
                            agent_telemetry::event!(
                                Warn,
                                "session_meta_change_override_lost",
                                session_id = &session_id,
                            );
                            tracing::warn!(
                                target: LOG_TARGET,
                                session_id = %session_id,
                                "error.type" = "poisoned",
                                "session_meta_change_override_lost"
                            );
                            None
                        }
                    };
                    match final_payload {
                        Some(args) if args.value != original => {
                            MetaChangeDecision::Modify { value: args.value }
                        }
                        _ => MetaChangeDecision::Allow,
                    }
                }
                // around 短路时直接采用订阅方的决定。
                Ok(decision) => decision,
                Err(error) => MetaChangeDecision::Reject {
                    reason: error.to_string(),
                },
            }
        })
    }

    fn change_post<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: MetaChangePayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.emit::<SessionMetaChangePostEvent>(envelope_for::<SessionMetaChangePostEvent, _>(
                session_id,
                MetaChangeAppliedPayload::from(payload),
            ));
        })
    }

    fn create<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: MetaCreatePayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let envelope = envelope_for::<SessionMetaCreateEvent, _>(session_id, payload);
            if let Err(_publish) = self.ctx.parallel::<SessionMetaCreateEvent>(envelope).await {
                agent_telemetry::event!(Warn, "session_meta_event_emit_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    event = SessionMetaCreateEvent::NAME,
                    "error.type" = "publish",
                    "session_meta_event_emit_failed"
                );
            }
        })
    }

    fn resume<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: MetaResumePayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.emit::<SessionMetaResumeEvent>(envelope_for::<SessionMetaResumeEvent, _>(
                session_id, payload,
            ));
        })
    }

    fn updated<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionMetaUpdatedPayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // 会话事实在构造信封前取好写进外层标签：目录、创建时刻与父子关系由创建/恢复
            // 事件登记，读侧翻译 `info` 时带出；会话没登记过时标签为空，读侧跳过这条增量。
            let tags = self.facts.tags(session_id);
            self.emit::<SessionMetaUpdatedEvent>(
                public_envelope_for::<SessionMetaUpdatedEvent, _>(session_id, payload)
                    .with_tags(tags),
            );
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/codeagent/session_meta.rs"]
mod tests;
