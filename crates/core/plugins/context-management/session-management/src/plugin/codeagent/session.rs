//! `session` 的 Cordis 适配入口：把 `Session` 绑定进 `SessionService`。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `SessionService::NAME` 解析，不需要依赖本插件。
//!
//! 事件接线：`session/created` / `session/state-restored` / `session/closed` / `message/created` /
//! `message/removed` 由 [`CordisEventSink`] 经 `ctx.emit` 发布，`session-meta` 等订阅方按需回填。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session::service::session_revert::events::MessageRemovedEvent;
use context_management_contracts::session::service::{
    MessageCreatedEvent,
    SessionClosedEvent, SessionCreatedEvent, SessionMetaService, SessionService,
    SessionStateRestoredEvent,
};
use context_management_contracts::session::session::{
    MessageCreatedPayload, SessionClosedPayload, SessionCreatedPayload, SessionStateRestoredPayload,
};
use context_management_contracts::session::session_revert::events::MessageRemovedPayload;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{
    Context, Event, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};
use core_runtime_services::http_server::HttpServerService;

use crate::codeagent::session::Session;
use crate::codeagent::session::config::SessionConfig;
use crate::codeagent::session::events::SessionEventSink;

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
            .require::<SessionMetaService>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let transcript = ctx.service_snapshot::<TranscriptService>()?;
        let meta = ctx.service_snapshot::<SessionMetaService>()?;
        let session = Session::new(
            transcript,
            meta,
            Arc::new(CordisEventSink {
                ctx: ctx.context().clone(),
            }),
            config.clone(),
        );

        // HTTP 端点里的删除是插件自身的行为，需要具体的 `Session`，在它被移进服务之前留一份。
        let http_session = session.clone();
        let sessions = Arc::new(SessionService {
            api: Box::new(session),
        });
        // HTTP 端点依赖宿主是否提供 HTTP 服务：提供时注册，未提供时插件照常发布服务。
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx)?;
            session_http::register(&ctx, &registrar, Arc::clone(&sessions), http_session)?;
        }
        ctx.provide(sessions)?;
        Ok(())
    }
}

/// 把 `Session` 的生命周期事件转发到 Cordis 事件总线；订阅方失败只记 warn，不外溢到会话层。
struct CordisEventSink {
    ctx: Context,
}

impl CordisEventSink {
    fn emit<E: Event>(&self, payload: E::Args) {
        if let Err(error) = self.ctx.emit::<E>(payload) {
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
    fn created(&self, payload: SessionCreatedPayload) {
        self.emit::<SessionCreatedEvent>(payload);
    }

    fn state_restored(&self, payload: SessionStateRestoredPayload) {
        self.emit::<SessionStateRestoredEvent>(payload);
    }

    fn closed(&self, payload: SessionClosedPayload) {
        self.emit::<SessionClosedEvent>(payload);
    }

    fn message_created(&self, payload: MessageCreatedPayload) {
        self.emit::<MessageCreatedEvent>(payload);
    }

    fn message_removed(&self, payload: MessageRemovedPayload) {
        self.emit::<MessageRemovedEvent>(payload);
    }
}
