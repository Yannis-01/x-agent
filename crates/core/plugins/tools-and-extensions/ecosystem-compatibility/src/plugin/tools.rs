//! Extension custom tools registered into the native Tool Runtime.

use codeagent_compatibility_plugin_host_manager::{
    PluginTool, SidecarBridge, SidecarError, SidecarErrorKind, ToolContext, ToolExecuteRequest,
    ToolExecuteResponse,
};
use std::{collections::HashMap, sync::Arc, time::Instant};
use tool_execution_contracts::{
    ScopeKey, ToolBodyOutput, ToolCatalog, ToolDefinition, ToolExecution, ToolExecutor, ToolName,
    ToolOutputDescriptor, ToolRawOutput, ToolRegistration, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolResult, ToolRuntimeError, ToolRuntimeService, ToolSourceId,
};

use crate::LOG_TARGET;

const DEFAULT_TOOL_BUDGET_MS: u64 = 600_000;

pub(crate) struct ExtensionTools {
    runtime: ToolRuntimeService,
    registrations: Vec<ToolRegistration>,
}

impl ExtensionTools {
    pub(crate) async fn install(
        bridge: &SidecarBridge,
        runtime: &ToolRuntimeService,
        scope: &ScopeKey,
        workspace: &str,
        declarations: Vec<PluginTool>,
    ) -> Self {
        let mut owners = HashMap::<String, ToolRegistrationOwner>::new();
        let mut registrations = Vec::new();
        for declaration in declarations {
            let owner = owners
                .entry(declaration.plugin_id.clone())
                .or_default()
                .clone();
            match register_tool(bridge, runtime, scope, declaration, owner, workspace) {
                Ok(registration) => registrations.push(registration),
                Err(error) => tracing::warn!(
                    target: LOG_TARGET,
                    error = %error,
                    "extension custom tool registration skipped"
                ),
            }
        }
        Self {
            runtime: runtime.clone(),
            registrations,
        }
    }

    pub(crate) async fn shutdown(self) {
        retire_tools(&self.runtime, &self.registrations).await;
    }
}

fn register_tool(
    bridge: &SidecarBridge,
    runtime: &ToolRuntimeService,
    scope: &ScopeKey,
    declaration: PluginTool,
    owner: ToolRegistrationOwner,
    workspace: &str,
) -> Result<ToolRegistration, ToolRuntimeError> {
    let source = ToolSourceId::new(format!(
        "codeagent/extension/{}/{}",
        declaration.plugin_id, declaration.tool.name
    ))?;
    let definition = build_definition(declaration, bridge.clone(), workspace)?;
    let options = ToolRegistrationOptions::new(owner, source);
    runtime.register(scope, definition, options)
}

fn build_definition(
    declaration: PluginTool,
    bridge: SidecarBridge,
    workspace: &str,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let PluginTool { plugin_id, tool } = declaration;
    let plugin_id: Arc<str> = Arc::from(plugin_id);
    let name = tool.name.clone();
    let tool_name: Arc<str> = Arc::from(name.clone());
    let workspace: Arc<str> = Arc::from(workspace);
    let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
        let bridge = bridge.clone();
        let plugin_id = plugin_id.clone();
        let tool_name = tool_name.clone();
        let workspace = workspace.clone();
        Box::pin(async move {
            execute_extension_tool(bridge, plugin_id, tool_name, workspace, execution).await
        })
    });
    ToolDefinition::new(
        ToolName::new(name)?,
        tool.description,
        serde_json::Value::Object(tool.parameters),
        Vec::new(),
        None,
        executor,
        output_descriptor(),
    )
}

async fn execute_extension_tool(
    bridge: SidecarBridge,
    plugin_id: Arc<str>,
    tool: Arc<str>,
    workspace: Arc<str>,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let prepared = execution.prepared();
    if prepared.context().request().is_cancelled() {
        return Err(ToolRuntimeError::Cancelled);
    }
    let budget_ms = remaining_budget(prepared.context().request().deadline);
    let context = ToolContext {
        session_id: prepared
            .context()
            .access()
            .caller()
            .session_id()
            .as_str()
            .to_owned(),
        call_id: prepared.call().call_id.as_str().to_owned(),
        directory: workspace.to_string(),
        worktree: workspace.to_string(),
    };
    let request = ToolExecuteRequest {
        plugin_id: plugin_id.to_string(),
        tool: tool.to_string(),
        // 边界契约里工具参数是 JSON 对象；模型给出的不是对象时按工具错误返回，不发给单元。
        args: match prepared.effective_arguments() {
            serde_json::Value::Object(arguments) => arguments.clone(),
            _ => {
                return Ok(produced(ToolExecuteResponse {
                    output: "tool arguments must be a JSON object".to_owned(),
                    is_error: true,
                    metadata: None,
                }));
            }
        },
        context,
        budget_ms,
    };
    match bridge.execute_tool(request).await {
        Ok(response) => Ok(produced(response)),
        Err(error) if error.json_rpc.is_some() => Ok(produced(remote_error(error))),
        Err(error) => Err(map_error(error)),
    }
}

fn produced(response: ToolExecuteResponse) -> ToolBodyOutput {
    let mut value = serde_json::json!({
        "output": response.output,
        "isError": response.is_error,
    });
    if let Some(metadata) = response.metadata {
        value["metadata"] = serde_json::Value::Object(metadata);
    }
    ToolBodyOutput::Produced(ToolRawOutput::new(value))
}

fn remote_error(error: SidecarError) -> ToolExecuteResponse {
    let output = error
        .json_rpc
        .as_ref()
        .map(|rpc| rpc.message.clone())
        .or_else(|| error.detail.clone())
        .unwrap_or_else(|| "extension tool failed".to_owned());
    ToolExecuteResponse {
        output,
        is_error: true,
        metadata: None,
    }
}

fn map_error(error: SidecarError) -> ToolRuntimeError {
    match error.kind {
        SidecarErrorKind::RequestTimeout => ToolRuntimeError::Timeout,
        _ => ToolRuntimeError::Execution {
            detail: error
                .detail
                .clone()
                .unwrap_or_else(|| format!("{:?}", error.kind)),
        },
    }
}

fn output_descriptor() -> ToolOutputDescriptor {
    Arc::new(|raw: &ToolRawOutput| {
        let value = raw.value();
        let output = value
            .get("output")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut result = ToolResult::text(output);
        result.is_error = value
            .get("isError")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if let Some(metadata) = value.get("metadata") {
            result.structured = (!metadata.is_null()).then(|| metadata.clone());
        }
        Ok(result)
    })
}

fn remaining_budget(deadline: Instant) -> u64 {
    let remaining = deadline.saturating_duration_since(Instant::now());
    u64::try_from(
        remaining
            .as_millis()
            .min(u128::from(DEFAULT_TOOL_BUDGET_MS)),
    )
    .unwrap_or(DEFAULT_TOOL_BUDGET_MS)
    .max(1)
}

async fn retire_tools(runtime: &ToolRuntimeService, registrations: &[ToolRegistration]) {
    for registration in registrations {
        match runtime.unregister(registration) {
            Ok(true) => {
                if let Err(error) = runtime.drain_registration(registration).await {
                    tracing::warn!(
                        target: LOG_TARGET,
                        tool = %registration.name().as_str(),
                        error = %error,
                        "extension custom tool drain failed"
                    );
                }
            }
            Ok(false) => tracing::warn!(
                target: LOG_TARGET,
                tool = %registration.name().as_str(),
                "extension custom tool registration was already absent"
            ),
            Err(error) => tracing::warn!(
                target: LOG_TARGET,
                tool = %registration.name().as_str(),
                error = %error,
                "extension custom tool unregister failed"
            ),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/tools.rs"]
mod tests;
