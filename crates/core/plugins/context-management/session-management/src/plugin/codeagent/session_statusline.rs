//! `session-statusline` 的 Cordis 适配入口：装配 [`SessionStatusline`]、注册 `statusLine`
//! 配置项与 v2 状态栏端点。
//!
//! 简报的业务实现在 [`codeagent::session_statusline`](crate::codeagent::session_statusline)：
//! 模型取自模型选择器，权限模式取自权限插件，标题取自会话查询，上下文窗口取自计量服务。
//! 本插件不持有业务状态，只把 `POST /api/v2/session/{sessionID}/statusline` 注册到当前运行
//! 代次的路由表，代次退役时随插件一起撤销。
//!
//! 依赖：`SessionService` 是必需的；`SessionPermissionModeQueryService`、`ContextTokenMeterService`
//! 与 `ToolCatalogService` 缺席时对应的简报字段保留请求体的值，`HttpServerService` 缺席时不
//! 注册端点。`ConfigSchemaRegistry` 在场时声明 `statusLine` 配置项；`SettingsProvider` 与
//! `SubprocessExecutorService` 都在场时执行状态栏命令，否则端点只报告未执行。
//! 会话工作目录的信任判定由宿主经
//! [`DirectoryTrust`](crate::codeagent::workspace_trust::DirectoryTrust) 端口注入，生产实现是
//! `workspace_management` 发布的 `WorkspaceService`（可选依赖，缺席时按未受信任处理，命令不执行）。
//!
//! TODO(session-statusline): 进程内的其他插件暂时只能经 HTTP 取状态简报。原因是本插件没有
//! 发布类型化的 Service 槽：按仓库约定，Service 槽要声明在契约层
//! （`context-management-contracts` / CodeAgentContracts），而契约层还没有状态栏的槽。契约补上
//! 之后，本插件在 `apply` 里 `provide` 简报句柄即可，不影响现有端点。

use std::convert::Infallible;
use std::sync::Arc;

use codeagent_plugin_workspace_management::WorkspaceService;
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ServiceLookupError};
use core_runtime_services::http_server::HttpServerService;
use permission_contracts::SessionPermissionModeQueryService;
use subprocess_contracts::SubprocessExecutorService;

#[path = "session_statusline_http.rs"]
mod session_statusline_http;

use crate::codeagent::session_statusline::{
    MeterUsage, SETTINGS_OWNER, STATUS_LINE_KEY, SessionStatusline, SettingsStatusline,
    SubprocessStatuslineRunner, register_fields,
};
use crate::codeagent::workspace_trust::DirectoryTrust;

/// `session-statusline` 的 Cordis 入口。
pub struct SessionStatuslinePlugin;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_statusline";

/// `apply` 阶段的失败。
#[derive(Debug, thiserror::Error)]
pub enum SessionStatuslinePluginError {
    /// 必需服务在装配期间被撤回或不可解析。
    #[error("session statusline dependency unavailable: {0}")]
    Lookup(#[from] ServiceLookupError),
    /// HTTP 端点注册失败。
    #[error("session statusline http endpoint registration failed: {0}")]
    Http(#[from] std::io::Error),
}

impl Plugin for SessionStatuslinePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionStatuslinePluginError;

    fn name(&self) -> &str {
        "codeagent.session-statusline"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 会话是否存在由会话服务确认；其余来源都可选，缺席时对应的简报字段保留请求体的值。
        // 信任判定由 workspace_management 提供；它缺席时按未受信任处理，命令不执行。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<SessionPermissionModeQueryService>()
            .optional::<ContextTokenMeterService>()
            .optional::<ToolCatalogService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<SubprocessExecutorService>()
            .optional::<WorkspaceService>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), SessionStatuslinePluginError> {
        // 模型选择器可能晚于本插件发布：保存根访问视图，在组装简报时解析模型。
        let statusline = SessionStatusline::new(
            context.service_snapshot::<SessionService>()?,
            context.context().root(),
        )
        .with_directory_trust(
            context
                .service_snapshot::<WorkspaceService>()
                .ok()
                .map(|workspace| workspace as Arc<dyn DirectoryTrust>),
        );
        let statusline = match context.service_snapshot::<SessionPermissionModeQueryService>() {
            Ok(query) => statusline.with_permission_mode_query(query),
            Err(_) => statusline,
        };
        let statusline = match context.service_snapshot::<ContextTokenMeterService>() {
            Ok(meter) => statusline.with_usage(Arc::new(MeterUsage::new(
                meter,
                context.service_snapshot::<ToolCatalogService>().ok(),
            ))),
            Err(_) => statusline,
        };
        // 配置服务可选：注册表在场时声明 `statusLine`，提供者在场时按会话的工作目录读取它。
        if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() {
            register_config_fields(&registry);
        }
        let statusline = match context.service_snapshot::<SettingsProvider>() {
            Ok(provider) => {
                statusline.with_settings(Arc::new(SettingsStatusline::new((*provider).clone())))
            }
            Err(_) => statusline,
        };
        // 子进程执行器可选：没有它时配置了命令也无法执行。
        let statusline = match context.service_snapshot::<SubprocessExecutorService>() {
            Ok(executor) => {
                statusline.with_runner(Arc::new(SubprocessStatuslineRunner::new(executor)))
            }
            Err(_) => statusline,
        };
        let statusline = Arc::new(statusline);
        // HTTP 服务可选：没有它时本插件不注册端点。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            session_statusline_http::register(&context, &registrar, statusline)?;
        }
        Ok(())
    }
}

/// 声明 `statusLine` 配置项。注册失败只记 warn，不阻止插件激活：后果只是状态栏命令保持
/// 未配置，端点照常报告未执行。
fn register_config_fields(registry: &ConfigSchemaRegistry) {
    if register_fields(registry).is_err() {
        agent_telemetry::event!(Warn, "session_statusline_settings_registration_failed");
        tracing::warn!(
            target: LOG_TARGET,
            owner = SETTINGS_OWNER,
            key = STATUS_LINE_KEY,
            "error.type" = "settings_registration",
            "session_statusline_settings_registration_failed"
        );
    }
}
