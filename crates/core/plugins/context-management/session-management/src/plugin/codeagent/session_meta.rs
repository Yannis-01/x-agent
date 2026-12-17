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

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::session_meta::{
    SessionMetaChangePostEvent, SessionMetaChangePreEvent, SessionMetaCreateEvent,
    SessionMetaResumeEvent, SessionMetaService, SessionMetaUpdatedEvent,
};
use context_management_contracts::session::service::{
    SessionCreatedEvent, SessionInfoGetEvent, SessionStateRestoredEvent,
};
use context_management_contracts::session::session::{
    SessionCreatedPayload, SessionStateRestoredPayload,
};
use context_management_contracts::session::session_meta::{
    MetaChangeAppliedPayload, MetaChangeDecision, MetaChangePayload, MetaCreatePayload,
    MetaResumePayload, SessionMetaUpdatedPayload,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{
    Context, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
    Service,
};
use core_contracts::SessionId;

use crate::codeagent::event_envelope::envelope_for;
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
        let meta = SessionMeta::new(
            transcript,
            Arc::new(store),
            Arc::new(CordisMetaEvents {
                ctx: ctx.context().clone(),
            }),
        );

        let created = meta.clone();
        ctx.on(Listener::<SessionCreatedEvent>::new(
            move |_ctx, envelope: EventEnvelope<SessionCreatedPayload>| {
                let meta = created.clone();
                async move {
                    meta.on_session_created(&envelope.session_id(), envelope.properties.params)
                        .await;
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))?;
        let restored = meta.clone();
        ctx.on(Listener::<SessionStateRestoredEvent>::new(
            move |_ctx, envelope: EventEnvelope<SessionStateRestoredPayload>| {
                let meta = restored.clone();
                async move {
                    meta.on_state_restored(&envelope.session_id()).await;
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))?;
        // 会话对象的元数据支撑字段：会话端点在返回前派发 `post/session/get`，这里就地补齐
        // `firstPrompt` / `customTitle` / `gitBranch`。字段表与取值口径在
        // `codeagent::session_meta::session_info`。
        ctx.on(Listener::<SessionInfoGetEvent>::around(
            |_ctx, mut body: serde_json::Value, next| {
                Box::pin(async move {
                    crate::codeagent::session_meta::session_info::fill_session_info(&mut body);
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
}

impl CordisMetaEvents {
    fn emit<E: Event>(&self, payload: E::Args) {
        if let Err(error) = self.ctx.emit::<E>(payload) {
            tracing::warn!(
                target: LOG_TARGET,
                event = E::NAME,
                error = %error,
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
                                    tracing::warn!(
                                        target: LOG_TARGET,
                                        session_id = %session_id,
                                        error.type = "poisoned",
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
                            tracing::warn!(
                                target: LOG_TARGET,
                                session_id = %session_id,
                                error.type = "poisoned",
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
            self.emit::<SessionMetaCreateEvent>(envelope_for::<SessionMetaCreateEvent, _>(
                session_id, payload,
            ));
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
            self.emit::<SessionMetaUpdatedEvent>(envelope_for::<SessionMetaUpdatedEvent, _>(
                session_id, payload,
            ));
        })
    }
}
