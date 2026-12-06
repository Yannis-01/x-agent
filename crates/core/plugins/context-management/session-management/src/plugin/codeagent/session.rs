//! `session` 的 Cordis 适配入口：把 `Session` 绑定进 `SessionService`，订阅活动事件并在
//! 空闲扫描任务里回收会话。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `SessionService::NAME` 解析，不需要依赖本插件。
//!
//! 事件接线：
//! - `session.created` / `session.state_restored` / `session.closed` 由 [`CordisEventSink`]
//!   经 `ctx.emit` 发布，`session-meta` 等订阅方按需回填；
//! - `session.activity_started` / `session.activity_stopped` 以全局监听器驱动租约计数；
//! - 空闲扫描任务用 [`PluginRunContext::spawn_task`] 交给运行代次托管：代次结束时会取消并
//!   等待任务退出，不需要额外的关闭信号。

use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use context_management_contracts::session::service::{
    SessionActivityStartedEvent, SessionActivityStoppedEvent, SessionClosedEvent,
    SessionCreatedEvent, SessionMetaService, SessionService, SessionStateRestoredEvent,
};
use context_management_contracts::session::session::{
    SessionClosedPayload, SessionCreatedPayload, SessionStateRestoredPayload,
};
use context_management_contracts::transcript::service::TranscriptService;
use core_runtime_services::http_server::HttpServerService;
use cordis_plugin_sdk::{
    Context, Event, GenerationCancellation, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, ResourceError, Service, ServiceLookupError,
};

use crate::codeagent::session::Session;
use crate::codeagent::session::config::SessionConfig;
use crate::codeagent::session::events::SessionEventSink;

#[path = "session_http.rs"]
mod session_http;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";

/// 空闲扫描的最小间隔：`SessionConfig::sweep_interval` 误配为 0 时不至于变成热循环。
const MIN_SWEEP_INTERVAL: Duration = Duration::from_millis(10);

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

        let started = session.clone();
        ctx.on(
            Listener::<SessionActivityStartedEvent>::new(move |_ctx, payload| {
                let session = started.clone();
                async move {
                    session.activity_started(&payload.session_id, payload.reason);
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )?;
        let stopped = session.clone();
        ctx.on(
            Listener::<SessionActivityStoppedEvent>::new(move |_ctx, payload| {
                let session = stopped.clone();
                async move {
                    session.activity_stopped(&payload.session_id, payload.reason);
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )?;

        // 扫描任务由运行代次托管：代次结束时被取消并等待退出。
        ctx.spawn_task(sweep_loop(
            session.clone(),
            ctx.cancellation(),
            config.sweep_interval,
        ))
        .map_err(|error| SessionPluginError::Resource(ResourceError::from(error)))?;

        // HTTP 端点里的删除是插件自身的行为，需要具体的 `Session`，在它被移进服务之前留一份。
        let http_session = session.clone();
        let sessions = Arc::new(SessionService {
            api: Box::new(session),
        });
        // HTTP 端点依赖宿主是否提供 HTTP 服务：提供时注册，未提供时插件照常发布服务。
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx)?;
            session_http::register(
                &ctx,
                &ctx.context(),
                &registrar,
                Arc::clone(&sessions),
                http_session,
            )?;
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
}

/// 空闲扫描：每个周期回收无租约且超过空闲阈值的会话，代次结束时退出。
pub(crate) async fn sweep_loop(
    session: Session,
    cancellation: GenerationCancellation,
    interval: Duration,
) {
    // 误配 0 不允许把扫描变成热循环：间隔下限取 10ms。
    let mut ticker = tokio::time::interval(interval.max(MIN_SWEEP_INTERVAL));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancellation.cancelled() => break,
            _ = ticker.tick() => {
                let reclaimed = session.sweep_idle(Instant::now()).await;
                if !reclaimed.is_empty() {
                    tracing::info!(
                        target: LOG_TARGET,
                        count = reclaimed.len(),
                        "session_idle_reclaimed"
                    );
                }
            }
        }
    }
}
