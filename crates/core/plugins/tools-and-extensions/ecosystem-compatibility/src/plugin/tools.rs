//! Extension custom tools registered into the native Tool Runtime.

use codeagent_compatibility_plugin_host_manager::{
    PluginTool, SidecarBridge, SidecarError, SidecarErrorKind, ToolContext, ToolExecuteRequest,
    ToolExecuteResponse,
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::Instant,
};
use tool_execution_contracts::{
    ScopeKey, ToolBodyOutput, ToolCatalog, ToolDefinition, ToolExecution, ToolExecutor, ToolName,
    ToolOutputDescriptor, ToolRawOutput, ToolRegistration, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolResult, ToolRuntimeError, ToolRuntimeService, ToolSourceId,
};

use crate::LOG_TARGET;

use super::extensions::EXTENSION_PREFIX;

/// 插件扩展工具的命名空间前缀。`ToolName` 只接受字母、数字、`_`、`-` 与 `.`，
/// 因此用 `.` 分隔；插件名不含 `.`，前缀解析没有歧义。
const TOOL_NAMESPACE: &str = "plugin.";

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
            match register_tool(
                bridge,
                runtime,
                scope,
                declaration,
                owner,
                workspace,
            ) {
                Ok(registration) => registrations.push(registration),
                Err(error) => {
                    agent_telemetry::event!(Warn, "extension custom tool registration skipped");
                    tracing::warn!(
                        target: LOG_TARGET,
                        error = %error,
                        "extension custom tool registration skipped"
                    )
                },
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
    let PluginTool { plugin_id, tool } = declaration;
    let plugin_name = extension_plugin_name(&plugin_id);
    // 固定三段式 plugin.<插件名>.<脚本文件名词干>.<工具名>：同一插件的不同脚本
    // 声明同名工具时互不覆盖，名称也不随声明顺序变化。
    let (registered, wire) = match &plugin_name {
        Some(name) => {
            let stem = extension_file_stem(&plugin_id).unwrap_or_else(|| "extension".to_owned());
            (
                format!("{TOOL_NAMESPACE}{name}.{stem}.{}", tool.name),
                tool.name.clone(),
            )
        }
        None => (tool.name.clone(), tool.name.clone()),
    };
    let source = ToolSourceId::new(format!("codeagent/extension/{plugin_id}/{}", tool.name))?;
    let definition = build_definition(
        registered,
        wire,
        plugin_id,
        tool.description.clone(),
        serde_json::Value::Object(tool.parameters),
        bridge.clone(),
        workspace,
    )?;
    let options = ToolRegistrationOptions::new(owner, source);
    runtime.register(scope, definition, options)
}

/// 扩展脚本的文件名词干，用来区分同一插件里不同脚本的同名工具。
/// `ToolName` 不接受的字符替换为 `-`，为空时回退为 `extension`。
fn extension_file_stem(plugin_id: &str) -> Option<String> {
    let file = plugin_id.rsplit(':').next()?;
    let name = file.rsplit(['/', '\\']).next()?;
    let stem = name.split('.').next().filter(|stem| !stem.is_empty())?;
    let sanitized: String = stem
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '-'
            }
        })
        .collect();
    (!sanitized.is_empty()).then_some(sanitized)
}

/// 插件扩展 ID 里的插件名；旧扩展返回 `None`。
fn extension_plugin_name(plugin_id: &str) -> Option<&str> {
    let rest = plugin_id.strip_prefix(EXTENSION_PREFIX)?;
    let end = rest.find('@')?;
    Some(&rest[..end])
}

fn build_definition(
    registered: String,
    wire: String,
    plugin_id: String,
    description: String,
    parameters: serde_json::Value,
    bridge: SidecarBridge,
    workspace: &str,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let plugin_id: Arc<str> = Arc::from(plugin_id);
    let registered: Arc<str> = Arc::from(registered);
    let wire: Arc<str> = Arc::from(wire);
    let workspace: Arc<str> = Arc::from(workspace);
    let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
        let bridge = bridge.clone();
        let plugin_id = plugin_id.clone();
        let tool_name = wire.clone();
        let workspace = workspace.clone();
        Box::pin(async move {
            execute_extension_tool(bridge, plugin_id, tool_name, workspace, execution).await
        })
    });
    ToolDefinition::new(
        ToolName::new(registered.to_string())?,
        description,
        parameters,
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
    let session_id = prepared
        .context()
        .access()
        .caller()
        .session_id()
        .as_str()
        .to_owned();
    let directory = tool_directory(&bridge, &plugin_id, &session_id, &workspace);
    let context = ToolContext {
        session_id,
        call_id: prepared.call().call_id.as_str().to_owned(),
        directory: directory.clone(),
        worktree: directory,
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

/// 工具执行的目录：插件扩展使用会话 cwd，未知时用户级扩展回退到插件安装根目录；
/// 旧扩展保持固定 workspace，行为不变。
fn tool_directory(
    bridge: &SidecarBridge,
    plugin_id: &str,
    session_id: &str,
    workspace: &str,
) -> String {
    if !plugin_id.starts_with(EXTENSION_PREFIX) {
        return workspace.to_owned();
    }
    bridge
        .session_cwd(session_id)
        .or_else(|| bridge.plugin_root(plugin_id))
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| workspace.to_owned())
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
                    agent_telemetry::event!(Warn, "extension custom tool drain failed");
                    tracing::warn!(
                        target: LOG_TARGET,
                        tool = %registration.name().as_str(),
                        error = %error,
                        "extension custom tool drain failed"
                    );
                }
            }
            Ok(false) => {
                agent_telemetry::event!(
                    Warn,
                    "extension custom tool registration was already absent",
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    tool = %registration.name().as_str(),
                    "extension custom tool registration was already absent"
                )
            },
            Err(error) => {
                agent_telemetry::event!(Warn, "extension custom tool unregister failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    tool = %registration.name().as_str(),
                    error = %error,
                    "extension custom tool unregister failed"
                )
            },
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/tools.rs"]
mod tests;
