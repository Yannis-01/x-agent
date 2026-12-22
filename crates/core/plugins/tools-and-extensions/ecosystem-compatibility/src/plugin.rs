//! CodeAgent 扩展脚本的 Cordis 适配器。

mod activation;
pub mod discovery;
pub mod extensions;
mod factory;
mod hooks;
mod reload;
mod tools;

pub use discovery::DiscoverySources;
pub use factory::{Activation, Factory};
pub use reload::{LegacyReloadSources, LegacySessionGrants};

use codeagent_compatibility_plugin_host_manager::{
    ActiveSession as WireActiveSession, SidecarBridge,
};
use codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService;
use context_management_contracts::session::service::{
    ActiveSession as CoreActiveSession, ActiveSessionChangedEvent, ActiveSessionService,
};
use cordis_plugin_sdk::{InjectSpec, Listener, Plugin, PluginRunContext};
use plugin_management_contracts::{PluginExtensionService, PluginManagementService};
use std::path::Path;
use std::{convert::Infallible, io, sync::Arc};
use tool_execution_contracts::{ScopeKey, ToolRuntimeService};

/// Cordis 组件名；逻辑插件身份见 [`crate::DESCRIPTOR`]。
pub const COMPONENT_ID: &str = "codeagent-extension-sidecar";

/// 本组件的日志目标；bootstrap 的诊断过滤使用同一个字符串。
pub const LOG_TARGET: &str = "codeagent_extension_sidecar";

pub struct ExtensionSidecarConfig {
    pub bridge: SidecarBridge,
    pub scope: ScopeKey,
    pub workspace: Arc<str>,
    /// 旧扩展的发现来源；`server.reload` 的扩展重载按它重新扫描。
    pub discovery: DiscoverySources,
    /// 会话范围的桥接上按它裁剪新登记扩展的授权；非会话范围时为空。
    pub legacy_grants: Option<LegacySessionGrants>,
}

pub struct ExtensionSidecarPlugin;

#[cfg(test)]
#[path = "../tests/unit/plugin_active_session.rs"]
mod tests;

impl Plugin for ExtensionSidecarPlugin {
    type Config = ExtensionSidecarConfig;
    type Input = ExtensionSidecarConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        COMPONENT_ID
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<SseEventBusService>()
            .optional::<ActiveSessionService>()
            // npm 扩展的安装走子进程服务；没有挂载时跳过 npm 扩展。
            .optional::<subprocess_contracts::SubprocessExecutorService>()
            // 插件管理先于本插件挂载；它没有挂载时扩展服务仍然发布，只是没人登记。
            .optional::<PluginManagementService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let tool_runtime = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(io::Error::other)?;
        let activation = Arc::new(activation::UnitActivation::new(
            config.bridge.clone(),
            tool_runtime,
            config.scope.clone(),
            config.workspace.clone(),
        ));
        if let Err(error) = activation::install(&context, activation.clone()) {
            agent_telemetry::event!(Error, "extension unit activation setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension unit activation setup failed");
            return Err(error);
        }
        let registry = extensions::ExtensionRegistry::new(
            config.bridge.clone(),
            Some(Arc::clone(&activation)),
        );
        let service = Arc::new(PluginExtensionService::new(registry));
        context
            .provide(Arc::clone(&service))
            .map_err(io::Error::other)?;
        // 主动登记：插件管理不声明本服务为可选依赖，避免 Cordis 因可选依赖
        // 出现而重启它、重复登记技能/命令/子代理/MCP。
        if let Ok(management) = context.service_snapshot::<PluginManagementService>()
            && management
                .register_extension_service(Arc::clone(&service))
                .await
                .is_err()
        {
            agent_telemetry::event!(Warn, "plugin management refused the extension service");
            tracing::warn!(
                target: LOG_TARGET,
                { "error.type" = "service_rejected" },
                "plugin management refused the extension service"
            );
        }
        // 工具策略进程级注册，但派发按会话过滤：会话级 bridge 只把钩子发给该会话
        // 已授权的插件，不会成为其他会话的审批处理器。
        if let Err(error) =
            hooks::install_tool_before(&context, &config.bridge, config.scope.clone()).await
        {
            agent_telemetry::event!(Error, "extension sidecar tool-before setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar tool-before setup failed");
            return Err(error);
        }
        if let Err(error) =
            hooks::install_tool_after(&context, &config.bridge, config.scope.clone()).await
        {
            agent_telemetry::event!(Error, "extension sidecar tool-after setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar tool-after setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_permission_ask(&context, &config.bridge).await {
            agent_telemetry::event!(Error, "extension sidecar permission setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar permission setup failed");
            return Err(error);
        }
        let event_task = match hooks::install_event_notify(&context, &config.bridge) {
            Ok(task) => Some(task),
            Err(error) => {
                agent_telemetry::event!(Error, "extension sidecar event setup failed");
                tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar event setup failed");
                return Err(error);
            }
        };
        if let Err(error) = install_active_session(&context, &config.bridge, &config.workspace) {
            agent_telemetry::event!(Error, "extension sidecar active session setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar active session setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_model_request(&context, &config.bridge) {
            agent_telemetry::event!(Error, "extension sidecar model request setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar model request setup failed");
            return Err(error);
        }
        let agent_index = hooks::shared_agent_index();
        if let Err(error) =
            hooks::install_subagent_lifecycle(&context, &config.bridge, agent_index.clone())
        {
            agent_telemetry::event!(Error, "extension sidecar subagent lifecycle setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar subagent lifecycle setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_model_response(&context, &config.bridge) {
            agent_telemetry::event!(Error, "extension sidecar model response setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar model response setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_loop_llm_request(&context, &config.bridge, agent_index) {
            agent_telemetry::event!(Error, "extension sidecar loop llm request setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar loop llm request setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_session_compacting(&context, &config.bridge) {
            agent_telemetry::event!(Error, "extension sidecar compact setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar compact setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_compaction_autocontinue(&context, &config.bridge) {
            agent_telemetry::event!(Error, "extension sidecar compact autocontinue setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar compact autocontinue setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_session_info(&context, &config.bridge) {
            agent_telemetry::event!(Error, "extension sidecar session info setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar session info setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_session_restore(&context, &config.bridge) {
            agent_telemetry::event!(Error, "extension sidecar session restore setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar session restore setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_command_execute(&context, &config.bridge) {
            agent_telemetry::event!(Error, "extension sidecar command execute setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar command execute setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_command_definitions(&context, &config.bridge) {
            agent_telemetry::event!(Error, "extension sidecar command definitions setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar command definitions setup failed");
            return Err(error);
        }
        if let Err(error) = hooks::install_shell_env(&context, &config.bridge) {
            agent_telemetry::event!(Error, "extension sidecar shell env setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar shell env setup failed");
            return Err(error);
        }
        let mut discovery = config.discovery.clone();
        if let Ok(subprocess) =
            context.service_snapshot::<subprocess_contracts::SubprocessExecutorService>()
        {
            discovery = discovery.with_subprocess((*subprocess).clone());
        }
        if let Err(error) = reload::mount(
            &context,
            LegacyReloadSources {
                bridge: config.bridge.clone(),
                workspace: Arc::clone(&config.workspace),
                discovery,
                grants: config.legacy_grants.clone(),
            },
        ) {
            agent_telemetry::event!(Error, "extension sidecar reload setup failed");
            tracing::error!(target: LOG_TARGET, { "error.type" = ?error.kind() }, "extension sidecar reload setup failed");
            return Err(error);
        }

        let bridge = config.bridge.clone();
        context
            .defer("extension-sidecar-shutdown", move || async move {
                if let Some(event_task) = event_task {
                    event_task.abort();
                }
                activation.shutdown().await;
                if let Err(error) = bridge.shutdown().await {
                    activation::warn_sidecar_failure(
                        &error,
                        "extension sidecar shutdown failed",
                        None,
                    );
                }
                Ok::<_, io::Error>(())
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

fn install_active_session(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
    workspace: &Arc<str>,
) -> io::Result<()> {
    let bridge = bridge.clone();
    let workspace = Arc::clone(workspace);
    context
        .on(Listener::<ActiveSessionChangedEvent>::observer(
            move |_, changed| {
                let bridge = bridge.clone();
                let workspace = Arc::clone(&workspace);
                async move {
                    let active = active_for_workspace(changed.active.as_ref(), workspace.as_ref());
                    if let Err(error) = bridge.set_active(active).await {
                        agent_telemetry::event!(Warn, "active_session_notify_failed");
                        tracing::warn!(target: LOG_TARGET, { "error.type" = ?error.kind }, "active_session_notify_failed");
                    }
                    // 插件扩展按各自的会话策略判断可见性，不能用 workspace 过滤。
                    let unfiltered = changed.active.as_ref().map(|active| WireActiveSession {
                        session_id: active.session_id.to_string(),
                        cwd: active.cwd.to_string_lossy().into_owned(),
                    });
                    if let Err(error) = bridge.set_extension_active(unfiltered).await {
                        agent_telemetry::event!(Warn, "active_session_notify_failed");
                        tracing::warn!(target: LOG_TARGET, { "error.type" = ?error.kind }, "active_session_notify_failed");
                    }
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

fn active_for_workspace(
    active: Option<&CoreActiveSession>,
    workspace: &str,
) -> Option<WireActiveSession> {
    let active = active.filter(|active| path_contains(Path::new(workspace), &active.cwd))?;
    Some(WireActiveSession {
        session_id: active.session_id.to_string(),
        cwd: active.cwd.to_string_lossy().into_owned(),
    })
}

fn path_contains(root: &Path, candidate: &Path) -> bool {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let candidate = std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    candidate == root || candidate.starts_with(&root)
}
