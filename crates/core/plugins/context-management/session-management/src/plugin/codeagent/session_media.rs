//! `session-media` 的 Cordis 适配入口：装配 [`SessionMedia`]、发布 `SessionMediaService`，
//! 并启动属于本运行代次的空间策略周期任务。
//!
//! 服务类型由契约层 `context-management-contracts` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖（无必需依赖）→ `apply` 提供服务实例并启动
//! 周期任务；调用方只依赖契约层即可按 `SessionMediaService::NAME` 解析。
//!
//! 媒体根与会话、转录一致：`{config_home}/projects`。周期任务只执行已注册的空间策略；没有
//! 策略时每次触发都直接返回，不扫描磁盘。

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use context_management_contracts::session::service::{
    SessionClosedEvent, SessionDeletedEvent, SessionMediaService, SessionService,
};
use context_management_contracts::session::session::{SessionClosedPayload, SessionDeletedPayload};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use core_runtime_services::http_server::HttpServerService;

use crate::codeagent::event_envelope::unpack;
use crate::codeagent::session::config::config_home as default_config_home;
use crate::codeagent::session_media::SessionMedia;
use crate::codeagent::session_media::space::{DEFAULT_ENFORCE_INTERVAL, run_periodic};
use context_management_contracts::EventEnvelope;

#[path = "session_media_http.rs"]
mod session_media_http;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_media";

/// `session-media` 的 Cordis 入口。
pub struct SessionMediaPlugin;

/// 插件配置。
#[derive(Clone, Debug)]
pub struct SessionMediaConfig {
    /// 配置根目录；媒体根是它下面的 `projects/`。
    pub config_home: PathBuf,
    /// 空间策略的周期；`None` 使用默认值（10 分钟）。
    pub enforce_interval: Option<Duration>,
    pub event_writer: crate::codeagent::session_media::SessionMediaWriter,
}

impl Default for SessionMediaConfig {
    fn default() -> Self {
        Self {
            config_home: default_config_home(),
            enforce_interval: None,
            event_writer: Default::default(),
        }
    }
}

/// `apply` 阶段的失败。
#[derive(Debug, thiserror::Error)]
pub enum SessionMediaPluginError {
    /// 服务发布失败。
    #[error("session media resource registration failed: {0}")]
    Resource(#[from] ResourceError),
    /// 周期任务未能启动（运行代次已结束）。
    #[error("session media enforcement task was not started: {0}")]
    Task(String),
    /// HTTP 端点注册失败。
    #[error("session media http endpoint registration failed: {0}")]
    Http(#[from] std::io::Error),
    /// 存储初始化失败。
    #[error("session media storage setup failed: {0}")]
    Setup(String),
}

impl Plugin for SessionMediaPlugin {
    type Config = SessionMediaConfig;
    type Input = SessionMediaConfig;
    type PrepareError = Infallible;
    type ApplyError = SessionMediaPluginError;

    fn name(&self) -> &str {
        SessionMediaService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 媒体存储只依赖配置根目录；HTTP 服务可选，缺席时只提供进程内接口。
        // 会话服务同样可选：它在场时媒体端点在读之前先按会话存在性给 404。
        InjectSpec::none()
            .optional::<HttpServerService>()
            .optional::<SessionService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), SessionMediaPluginError> {
        let media = SessionMedia::new(input.config_home.clone())
            .map_err(|error| SessionMediaPluginError::Setup(error.to_string()))?;
        input.event_writer.bind(&media);
        context.provide(Arc::new(SessionMediaService {
            api: Box::new(media.clone()),
        }))?;
        // 会话关闭后清空它的缓存；会话删除后清理媒体目录。两者都作用于当前运行代次。
        context.on(Listener::<SessionClosedEvent>::observer({
            let media = media.clone();
            move |_, envelope: EventEnvelope<SessionClosedPayload>| {
                let (session_id, _) = unpack(envelope);
                media.clear_session_cache(&session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<SessionDeletedEvent>::observer({
            let media = media.clone();
            move |_, envelope: EventEnvelope<SessionDeletedPayload>| {
                let (session_id, _) = unpack(envelope);
                let media = media.clone();
                async move {
                    if let Err(error) = media.purge_session_media(&session_id).await {
                        agent_telemetry::event!(
                            Warn,
                            "session_media_purge_failed",
                            session_id = session_id.as_str(),
                        );
                        tracing::warn!(
                            target: LOG_TARGET,
                            session_id = session_id.as_str(),
                            "error.type" = crate::diagnostics::media_error_type(&error),
                            "session_media_purge_failed"
                        );
                    }
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            session_media_http::register(&context, &registrar, media.clone())?;
        }
        let interval = input.enforce_interval.unwrap_or(DEFAULT_ENFORCE_INTERVAL);
        if interval.is_zero() {
            agent_telemetry::event!(
                Warn,
                "session_media_enforcement_interval_is_zero; using default",
            );
            tracing::warn!(
                target: LOG_TARGET,
                "session_media_enforcement_interval_is_zero; using default"
            );
        }
        context
            .spawn_task(run_periodic(media, interval))
            .map_err(|error| SessionMediaPluginError::Task(error.to_string()))?;
        Ok(())
    }
}
