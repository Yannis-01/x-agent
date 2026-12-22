//! `Workflow` 模型工具：脚本 / 脚本路径 / 命名工作流三个来源。
//!
//! 入参优先级与设计一致：`scriptPath` > `script` > `name`。工具同步跑完一次运行后
//! 返回终态摘要（后台化与"已启动"回执留给接线阶段）；入参错误只引用字段名，不回显
//! 脚本或提示词。

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolName, ToolRawOutput, ToolResult,
    ToolRuntimeError,
};

use context_management_contracts::context::service::context::events::ContextPreContextEvent;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ResourceError};
use model_access_contracts::inference::ToolSchema;

use crate::workflow::api::service::{ServiceError, WorkflowService};
use crate::workflow::execution::sandbox::CallerIdentity;

/// 工具名。
pub const WORKFLOW_TOOL: &str = "Workflow";

const DESCRIPTION: &str = "Run a workflow script that orchestrates many independent subagents. Provide one of script, scriptPath or name.";

/// 一次工具调用的业务失败。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolFailure {
    /// 稳定错误码。
    pub code: &'static str,
    /// 固定说明（不回显脚本内容）。
    pub reason: String,
}

/// 运行 `Workflow` 工具。
pub fn run(service: &WorkflowService, arguments: &Value) -> Result<Value, ToolFailure> {
    run_with_caller(service, arguments, None)
}

/// 带调用方身份运行 `Workflow` 工具。
pub fn run_with_caller(
    service: &WorkflowService,
    arguments: &Value,
    caller: Option<&CallerIdentity>,
) -> Result<Value, ToolFailure> {
    let Some(object) = arguments.as_object() else {
        return Err(invalid(
            "expected an object with script, scriptPath or name",
        ));
    };
    let allowed = ["script", "scriptPath", "name", "args"];
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid(
            "unknown field: expected script, scriptPath, name or args",
        ));
    }
    let script = object.get("script").and_then(Value::as_str);
    let script_path = object.get("scriptPath").and_then(Value::as_str);
    let name = object.get("name").and_then(Value::as_str);
    if script.is_none() && script_path.is_none() && name.is_none() {
        return Err(invalid("one of script, scriptPath or name is required"));
    }
    let now_ms = now_ms();
    let args_json = object
        .get("args")
        .map(|args| serde_json::to_string(args).unwrap_or_else(|_| "null".to_owned()))
        .unwrap_or_else(|| "null".to_owned());
    if let Some(path) = script_path
        && !service.allows_script_path(std::path::Path::new(path))
    {
        return Err(invalid(
            "scriptPath must be inside the workflow storage directory",
        ));
    }
    // 命名工作流后台启动：立即回执，随后用运行列表/详情查询进展。
    if script.is_none()
        && script_path.is_none()
        && let Some(name) = name
    {
        let run_id = service
            .start_named_with_options(name, &args_json, caller, now_ms)
            .map_err(failure)?;
        return Ok(json!({
            "runId": run_id,
            "name": name,
            "status": "running",
            "agents": 0,
        }));
    }
    let completed = if let Some(path) = script_path {
        let source = std::fs::read_to_string(path).map_err(|_| ToolFailure {
            code: "workflow_not_found",
            reason: "the script path could not be read".to_owned(),
        })?;
        let name = std::path::Path::new(path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("workflow");
        service.run_source_with_caller(name, &source, &args_json, caller, now_ms)
    } else if let Some(source) = script {
        service.run_source_with_caller("workflow", source, &args_json, caller, now_ms)
    } else {
        service.run_named_with_caller(name.unwrap_or_default(), &args_json, caller, now_ms)
    };
    let completed = completed.map_err(failure)?;
    Ok(json!({
        "runId": completed.accepted.run_id,
        "name": completed.state.name,
        "status": completed.state.status.as_str(),
        "result": completed.outcome.result,
        "agents": completed.outcome.agent_calls,
    }))
}

/// 调用方会话是否为子代理的判定端口；装配方接会话服务，测试用假实现。
pub trait SubagentGuard: Send + Sync {
    /// 该会话是否是子代理会话。
    fn is_subagent<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<bool, String>>;
}

/// 执行前检查调用方不是子代理；通过后走 [`run_with_caller`]。
pub async fn run_checked(
    service: &WorkflowService,
    arguments: &Value,
    caller: Option<&CallerIdentity>,
    guard: Option<&dyn SubagentGuard>,
) -> Result<Value, ToolFailure> {
    if let (Some(guard), Some(caller)) = (guard, caller) {
        match guard.is_subagent(&caller.session_id).await {
            Ok(true) => {
                return Err(ToolFailure {
                    code: "workflow_nested_not_allowed",
                    reason: "the Workflow tool cannot be started from a subagent session"
                        .to_owned(),
                });
            }
            Ok(false) => {}
            Err(_) => {
                return Err(ToolFailure {
                    code: "workflow_caller_unresolved",
                    reason: "the caller session could not be resolved".to_owned(),
                });
            }
        }
    }
    run_with_caller(service, arguments, caller)
}

/// 构造 `Workflow` 的工具定义。
pub fn definition(service: Arc<WorkflowService>) -> Result<ToolDefinition, ToolRuntimeError> {
    definition_with_guard(service, None)
}

/// 构造带子代理判定端口的 `Workflow` 工具定义。
pub fn definition_with_guard(
    service: Arc<WorkflowService>,
    guard: Option<Arc<dyn SubagentGuard>>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let service = Arc::clone(&service);
    Ok(ToolDefinition::new(
        tool_name()?,
        DESCRIPTION,
        input_schema(),
        Vec::new(),
        None,
        Arc::new(move |execution| {
            let service = Arc::clone(&service);
            let guard = guard.clone();
            Box::pin(async move {
                let caller = caller_of(&execution)?;
                let arguments = execution.prepared().effective_arguments().clone();
                Ok(
                    match run_checked(
                        service.as_ref(),
                        &arguments,
                        Some(&caller),
                        guard.as_deref(),
                    )
                    .await
                    {
                        Ok(value) => ToolBodyOutput::Produced(ToolRawOutput::new(value)),
                        Err(failure) => ToolBodyOutput::Denied {
                            reason: failure.reason,
                            code: Some(failure.code.to_owned()),
                        },
                    },
                )
            })
        }),
        Arc::new(describe_output),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_validate_input(Arc::new(|arguments| run_shape_check(arguments).map(|_| ()))))
}

/// `Workflow` 的输入 schema。
fn input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "script": {"type": "string", "minLength": 1},
            "scriptPath": {"type": "string", "minLength": 1},
            "name": {"type": "string", "minLength": 1},
            "args": {"type": "object"}
        }
    })
}

/// 只校验形状，不读文件、不执行：供 schema 校验器复用。
fn run_shape_check(arguments: &Value) -> Result<(), ToolRuntimeError> {
    let Some(object) = arguments.as_object() else {
        return Err(invalid_input(
            "expected an object with script, scriptPath or name",
        ));
    };
    let allowed = ["script", "scriptPath", "name", "args"];
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid_input(
            "unknown field: expected script, scriptPath, name or args",
        ));
    }
    let present = ["script", "scriptPath", "name"]
        .iter()
        .any(|key| object.get(*key).and_then(Value::as_str).is_some());
    if !present {
        return Err(invalid_input(
            "one of script, scriptPath or name is required",
        ));
    }
    Ok(())
}

/// 把业务失败映射成固定文案与稳定错误码。
fn failure(error: ServiceError) -> ToolFailure {
    let reason = error.to_string();
    let code = match error {
        ServiceError::NotFound(_) => "workflow_not_found",
        ServiceError::Rejected(_) => "workflow_rejected",
        ServiceError::Control(_) => "workflow_control",
        ServiceError::Run(_) | ServiceError::Io(_) => "workflow_failed",
    };
    ToolFailure { code, reason }
}

/// 从工具执行上下文取可信调用方身份；空会话属于调用错误。
fn caller_of(execution: &ToolExecution) -> Result<CallerIdentity, ToolRuntimeError> {
    let caller = execution.prepared().context().access().caller();
    let session = caller.session_id().clone();
    let agent = caller.agent_id().clone();
    if session.is_empty() {
        return Err(invalid_input("the trusted caller identity has no session"));
    }
    Ok(CallerIdentity::new(session.as_str(), agent.as_str()))
}

/// 子代理会话的 `query_source` 取值。
const SUBAGENT_QUERY_SOURCE: &str = "subagent";

/// 在给定 `query_source` 的会话里，`Workflow` 工具是否对模型可见。
///
/// 子代理会话里不可见：工作流不能在子代理内再次发起（设计 8.2/10.4 节）。
pub fn workflow_tool_visible(query_source: &str) -> bool {
    query_source != SUBAGENT_QUERY_SOURCE
}

/// 返回去掉 `Workflow` 工具之后的新名单；其余工具保持原顺序。
pub fn without_workflow_tool(tools: &[ToolSchema]) -> Vec<ToolSchema> {
    tools
        .iter()
        .filter(|tool| tool.name.as_str() != WORKFLOW_TOOL)
        .cloned()
        .collect()
}

/// 挂在 `pre/context` 上的监听器：子代理会话里隐藏 `Workflow` 工具。
pub fn visibility_listener() -> Listener<ContextPreContextEvent> {
    Listener::<ContextPreContextEvent>::mapper(|_, mut payload| async move {
        if !workflow_tool_visible(&payload.query_source.0) {
            payload.tools = without_workflow_tool(&payload.tools);
        }
        Ok(payload)
    })
}

/// 把可见性监听器登记到插件代次上；代次退出时自动撤销。
pub fn mount_visibility(context: &PluginRunContext) -> Result<(), ResourceError> {
    context
        .on(visibility_listener().options(ListenerOptions::global()))
        .map(|_| ())
}

/// 入参形状错误：只引用字段名。
fn invalid(detail: &'static str) -> ToolFailure {
    ToolFailure {
        code: "workflow_invalid_input",
        reason: detail.to_owned(),
    }
}

/// 入参形状错误（工具运行时侧）。
fn invalid_input(detail: &'static str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(WORKFLOW_TOOL).expect("the constant tool name is valid"),
        detail: detail.to_owned(),
    }
}

/// 工具名。
fn tool_name() -> Result<ToolName, ToolRuntimeError> {
    ToolName::new(WORKFLOW_TOOL)
}

/// 把载荷物化成模型可读的一段文本，同时保留结构化值。
fn describe_output(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let value = raw.value().clone();
    let content = match value.get("status").and_then(Value::as_str) {
        Some("running") => "workflow started".to_owned(),
        Some("completed") => format!(
            "workflow {} completed with {} agents",
            value
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("workflow"),
            value.get("agents").and_then(Value::as_u64).unwrap_or(0)
        ),
        Some(status) => format!("workflow finished with status {status}"),
        None => "workflow finished".to_owned(),
    };
    Ok(ToolResult {
        content,
        structured: Some(value),
        truncated: false,
        is_error: false,
    })
}

/// 当前 Unix 毫秒。
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
