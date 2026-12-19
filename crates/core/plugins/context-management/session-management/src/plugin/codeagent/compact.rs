//! 在当前 Cordis 代次发布 `CompactService`。

use std::convert::Infallible;
use std::io;
use std::sync::Arc;

use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session_management::service::compact::CompactService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::HttpServerService;

use crate::codeagent::compact::Compact;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_compact";

/// 挂载压缩服务的 Cordis 插件。
pub struct CompactPlugin;

impl Plugin for CompactPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        CompactService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        // 摘要生成时解析 ContextService；提交边界时写回 SessionService。
        InjectSpec::none()
            .require::<SessionService>()
            .require::<session_state_contracts::SessionStateService>()
            .optional::<session_state_contracts::QueueRecoveryService>()
            .optional::<core_runtime_services::event_scopes::EventScopesService>()
            .optional::<core_runtime_services::recovery::WorkspaceReviewService>()
            .optional::<ContextService>()
            .optional::<ContextTokenMeterService>()
            .optional::<SessionMetaService>()
            .optional::<ToolCatalogService>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 使用当前代次的服务视图解析 ContextService。
        let compact = Compact::new(context.clone());
        let compact = Arc::new(CompactService {
            api: Box::new(compact),
        });
        context
            .provide(Arc::clone(&compact))
            .map_err(io::Error::other)?;
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            let sessions = context.get::<SessionService>().map_err(io::Error::other)?;
            super::compact_http::register(&context, &registrar, compact, sessions)?;
        } else {
            // 宿主没有提供 HTTP 服务：插件照常激活，但一个端点都没注册。
            tracing::info!(
                target: LOG_TARGET,
                plugin_name = CompactService::NAME,
                error.type = "service_unavailable",
                "session_http_endpoints_not_registered"
            );
        }
        Ok(())
    }
}
