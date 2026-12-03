//! `session-meta` 的 Cordis 适配入口：把 `SessionMeta` 绑定进 `SessionMetaService`，把
//! `MetaEventPort` 映射到 Cordis 事件总线。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖（转录）→ `apply` 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `SessionMetaService::NAME` 解析，不需要依赖本插件。
//!
//! 订阅约定（供业务领域插件遵循）：
//! - `session.meta.create` 与 `session.meta.change.pre` 是 waterfall：用 `Listener::mapper`
//!   订阅（返回改写后的载荷即 `Modify`，返回 `Err(CallbackError::new(reason))` 视为拦截），
//!   或用 `Listener::around` 短路返回 `Ok(MetaChangeDecision::Reject { .. })`；
//! - `session.created` / `session.state_restored` / `session.closed` /
//!   `session.meta.change.post` / `session.meta.resume` 是内部通知：用 `Listener::new` 订阅；
//! - 对外公共通知只有 `session.updated`（`SessionMetaUpdatedEvent`），由本插件在事件耐久
//!   提交并刷新 projection-cache 之后发布一次；领域插件不再各自发送公共 `session.updated`。

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::service::session::session_meta::{
    SessionMetaChangePostEvent, SessionMetaChangePreEvent, SessionMetaCreateEvent,
    SessionMetaResumeEvent, SessionMetaService, SessionMetaUpdatedEvent,
};
use context_management_contracts::session_management::service::session::transcript::TranscriptService;
use context_management_contracts::session_management::service::session::{
    SessionCreatedEvent, SessionStateRestoredEvent,
};
use context_management_contracts::session_management::session::session_meta::{
    MetaChangeDecision, MetaChangePayload, MetaCreateDecision, MetaCreatePayload,
    MetaResumePayload, SessionMetaUpdatedPayload,
};
use cordis_plugin_sdk::{
    CallbackError, Context, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext,
    ResourceError, Service,
};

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
        ctx.on(Listener::<SessionCreatedEvent>::new(move |_ctx, payload| {
            let meta = created.clone();
            async move {
                meta.on_session_created(&payload.session_id).await;
                Ok(())
            }
        })
        .options(ListenerOptions::global()))?;
        let restored = meta.clone();
        ctx.on(
            Listener::<SessionStateRestoredEvent>::new(move |_ctx, payload| {
                let meta = restored.clone();
                async move {
                    meta.on_state_restored(&payload.session_id).await;
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )?;
        ctx.provide(Arc::new(SessionMetaService {
            lifecycle: Box::new(meta.clone()),
            api: Box::new(meta),
        }))?;
        Ok(())
    }
}

/// 把 `MetaEventPort` 映射到 `session.meta.*` 内部 hook 与公共 `session.updated`。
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
            // waterfall 的终值只能由 terminal 之外的回调改写；这里把 terminal 收到的最终载荷
            // 带出来，与原始值比较后决定 `Modify` 还是 `Allow`。
            let final_args = Arc::new(Mutex::new(None::<MetaChangePayload>));
            let slot = final_args.clone();
            let result = self
                .ctx
                .waterfall::<SessionMetaChangePreEvent, _, _>(
                    payload,
                    move |args: MetaChangePayload| {
                        let slot = slot.clone();
                        async move {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(args);
                            }
                            Ok(MetaChangeDecision::Allow)
                        }
                    },
                )
                .await;
            match result {
                Ok(MetaChangeDecision::Allow) => {
                    let final_payload = final_args.lock().ok().and_then(|mut slot| slot.take());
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

    fn change_post<'a>(&'a self, payload: MetaChangePayload) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.emit::<SessionMetaChangePostEvent>(payload);
        })
    }

    fn create<'a>(&'a self, payload: MetaCreatePayload) -> BoxFuture<'a, MetaCreateDecision> {
        Box::pin(async move {
            let result = self
                .ctx
                .waterfall::<SessionMetaCreateEvent, _, _>(
                    payload,
                    |_args: MetaCreatePayload| async {
                        Ok::<MetaCreateDecision, CallbackError>(MetaCreateDecision::Allow)
                    },
                )
                .await;
            match result {
                Ok(decision) => decision,
                Err(error) => {
                    tracing::warn!(
                        target: LOG_TARGET,
                        event = SessionMetaCreateEvent::NAME,
                        error = %error,
                        "session_meta_create_failed"
                    );
                    MetaCreateDecision::Reject {
                        reason: error.to_string(),
                    }
                }
            }
        })
    }

    fn resume<'a>(&'a self, payload: MetaResumePayload) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.emit::<SessionMetaResumeEvent>(payload);
        })
    }

    fn updated<'a>(&'a self, payload: SessionMetaUpdatedPayload) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.emit::<SessionMetaUpdatedEvent>(payload);
        })
    }
}
