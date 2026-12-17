//! `session-fork` 的 Cordis 适配入口：只提供分叉的 HTTP 端点。
//!
//! 分叉的业务能力在 `session` 插件里（`SessionApi::fork_session` / `list_children`）：它拥有会话
//! 注册表与生命周期事件，分叉本质上是「派生出另一个会话」。本插件因此不发布服务、不持有业务状态，
//! 只把 `POST /api/v1|v2/session/{session_id}/fork` 注册到当前运行代次的路由表，代次退役时随插件
//! 一起撤销。
//!
//! 依赖：`SessionService`（转调分叉能力）是必需的，`HttpServerService` 可选——没有它时不注册端点。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session::service::{SessionForkService, SessionService};
use context_management_contracts::session::session::{ForkError, ForkMode, ForkOptions};
use context_management_contracts::session::session_fork::{
    ForkError as LegacyForkError, SessionForkApi,
};
use context_management_contracts::session::{MessageAnchor, SessionResponse};
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, ServiceLookupError};
use core_runtime_services::http_server::HttpServerService;

#[path = "session_fork_http.rs"]
mod session_fork_http;

/// 插件名：本插件不发布服务，名字只用于标识与日志。
const PLUGIN_NAME: &str = "codeagent.session-fork";

/// `session-fork` 的 Cordis 入口。
pub struct SessionForkPlugin;

/// `apply` 阶段的失败。
#[derive(Debug, thiserror::Error)]
pub enum SessionForkPluginError {
    /// 必需服务在装配期间被撤回或不可解析。
    #[error("session fork dependency unavailable: {0}")]
    Lookup(#[from] ServiceLookupError),
    /// HTTP 端点注册失败。
    #[error("session fork http endpoint registration failed: {0}")]
    Http(#[from] std::io::Error),
    /// 服务发布失败。
    #[error("session fork service publication failed: {0}")]
    Provide(#[from] ResourceError),
}

/// `SessionForkService` 的适配器：把历史的分叉端口转发到 session 插件自己的分叉能力。
///
/// 分叉的业务实现只有一份（`SessionApi::fork_session` / `list_children`，在 session 插件里）。
/// `agent-coordination` 等调用方按 `SessionForkService::NAME` 解析旧端口，这里做薄转发，
/// 旧端口因此不需要重复实现，也不会各自演化。
struct ForkFacade {
    sessions: Arc<SessionService>,
}

impl SessionForkApi for ForkFacade {
    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        at_anchor: Option<MessageAnchor>,
        custom_title: Option<String>,
        full: Option<bool>,
        disable_persistence: bool,
    ) -> BoxFuture<'a, Result<SessionId, LegacyForkError>> {
        Box::pin(async move {
            // 旧端口只有 clone 语义：内容形态固定 Clone，子代理形态由 SessionApi 自行指定。
            let options = ForkOptions {
                mode: ForkMode::Clone,
                // 主会话：fork 出来的会话需要自己的主转录。
                agent_id: None,
                at_anchor,
                custom_title,
                full,
                disable_persistence,
            };
            self.sessions
                .api
                .fork_session(session_id, options)
                .await
                .map(|outcome| outcome.session_id)
                .map_err(legacy_fork_error)
        })
    }

    fn list_children<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SessionResponse>, LegacyForkError>> {
        Box::pin(async move {
            self.sessions
                .api
                .list_children(session_id)
                .await
                .map_err(legacy_fork_error)
        })
    }
}

/// 新错误类型到旧端口的映射：`Unsupported` 在旧端口里没有对应变体，归为入参非法。
fn legacy_fork_error(error: ForkError) -> LegacyForkError {
    match error {
        ForkError::Unsupported => LegacyForkError::InvalidInput("fork is unsupported".to_owned()),
        ForkError::SessionNotFound => LegacyForkError::SessionNotFound,
        ForkError::AnchorNotFound => LegacyForkError::AnchorNotFound,
        ForkError::InvalidInput(message) => LegacyForkError::InvalidInput(message),
        ForkError::Persistence(message) => LegacyForkError::Persistence(message),
    }
}

impl Plugin for SessionForkPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionForkPluginError;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let sessions = context.service_snapshot::<SessionService>()?;
        // 旧端口 `SessionForkService` 继续发布：`agent-coordination` 等调用方按名字解析它，
        // 实现只是把调用转发到 session 插件。
        context.provide(Arc::new(SessionForkService {
            api: Box::new(ForkFacade {
                sessions: Arc::clone(&sessions),
            }),
        }))?;
        // HTTP 服务可选：没有它时本插件不注册端点。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            session_fork_http::register(
                &context,
                &registrar,
                Arc::clone(&sessions),
                context.context().root(),
            )?;
        }
        Ok(())
    }
}
