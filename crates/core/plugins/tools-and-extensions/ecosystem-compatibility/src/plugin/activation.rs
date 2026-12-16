//! 按需拉起单元：生态首次提交消息时（每轮上下文组装之前）确保单元就绪，内核启动与会话创建都不拉起；
//! 单元每次就绪后按它报告的工具核对 Tool Runtime 里的登记，有变化就重新登记。会话的打开与关闭交给 plugin-host-manager 判断空闲。

use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::LoopLifecycleStage;
use codeagent_compatibility_plugin_host_manager::{PluginTool, SidecarBridge, SidecarError};
use context_management_contracts::session::service::{SessionClosedEvent, SessionCreatedEvent};
use context_management_contracts::session::session::{SessionClosedPayload, SessionCreatedPayload};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{Listener, PluginRunContext};
use std::{io, sync::Arc};
use tokio::sync::Mutex;
use tool_execution_contracts::{ScopeKey, ToolRuntimeService};

use super::tools::ExtensionTools;
use crate::LOG_TARGET;

pub(crate) struct UnitActivation {
    bridge: SidecarBridge,
    runtime: Arc<ToolRuntimeService>,
    scope: ScopeKey,
    workspace: Arc<str>,
    /// 已登记的工具与登记时单元报告的声明。
    tools: Mutex<Option<(Vec<PluginTool>, ExtensionTools)>>,
}

impl UnitActivation {
    pub(crate) fn new(
        bridge: SidecarBridge,
        runtime: Arc<ToolRuntimeService>,
        scope: ScopeKey,
        workspace: Arc<str>,
    ) -> Self {
        Self {
            bridge,
            runtime,
            scope,
            workspace,
            tools: Mutex::new(None),
        }
    }

    /// 确保单元就绪，并让登记的工具与单元这次报告的一致：首次就绪时登记；之后某个插件加载恢复或失败、
    /// 工具声明变化时，撤下旧登记再按新声明登记。单元退出或拉起失败时工具保留，工具调用会重新拉起单元。
    pub(crate) async fn ensure(&self) {
        if let Err(error) = self.bridge.ensure_ready().await {
            warn_sidecar_failure(&error, "CodeAgent extension unit unavailable", None);
            return;
        }
        let declarations = self.bridge.tools().await;
        let mut tools = self.tools.lock().await;
        if tools
            .as_ref()
            .is_some_and(|(installed, _)| *installed == declarations)
        {
            return;
        }
        if let Some((_, previous)) = tools.take() {
            previous.shutdown().await;
        }
        let installed = ExtensionTools::install(
            &self.bridge,
            &self.runtime,
            &self.scope,
            &self.workspace,
            declarations.clone(),
        )
        .await;
        *tools = Some((declarations, installed));
        let plugins = self.bridge.snapshot().await.plugins;
        tracing::info!(target: LOG_TARGET, plugins = ?plugins, "CodeAgent extension tools registered");
    }

    pub(crate) async fn shutdown(&self) {
        if let Some((_, tools)) = self.tools.lock().await.take() {
            tools.shutdown().await;
        }
    }
}

pub(super) fn warn_sidecar_failure(
    error: &SidecarError,
    message: &'static str,
    plugin_id: Option<&str>,
) {
    tracing::warn!(
        target: LOG_TARGET,
        {
            "plugin.id" = plugin_id,
            "error.type" = ?error.kind,
            "rpc.error_code" = error.json_rpc.as_deref().map(|rpc| rpc.code),
            "rpc.reason_code" = error.registered_reason(),
        },
        "{message}"
    );
}

#[cfg(test)]
#[path = "../../tests/unit/plugin_activation.rs"]
mod tests;

pub(crate) fn install(
    context: &PluginRunContext,
    activation: Arc<UnitActivation>,
) -> io::Result<()> {
    let created = activation.clone();
    context
        .on(Listener::<SessionCreatedEvent>::observer(
            move |_, envelope: EventEnvelope<SessionCreatedPayload>| {
                let activation = created.clone();
                async move {
                    activation
                        .bridge
                        .session_opened(envelope.session_id().as_str())
                        .await;
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
    let closed = activation.clone();
    context
        .on(Listener::<SessionClosedEvent>::observer(
            move |_, envelope: EventEnvelope<SessionClosedPayload>| {
                let activation = closed.clone();
                async move {
                    activation
                        .bridge
                        .session_closed(envelope.session_id().as_str())
                        .await;
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
    context
        .on(Listener::<LoopLifecycleWaterfall>::around(
            move |_, input, next| {
                let activation = activation.clone();
                Box::pin(async move {
                    // 工具目录在首轮上下文组装前读取，单元必须在 Loop 开始前就绪。
                    if input.stage == LoopLifecycleStage::BeforeLoopStart
                        && activation
                            .bridge
                            .session_opened(input.session_id.as_str())
                            .await
                    {
                        activation.ensure().await;
                    }
                    next.run(input).await
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}
