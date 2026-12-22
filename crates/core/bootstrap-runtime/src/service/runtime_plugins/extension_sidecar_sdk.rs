//! Core-side implementation of the four SDK calls offered to extensions.

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, Prompt, RunAgentRequest,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_compatibility_plugin_host_manager::{
    ServiceCall, ServiceErrorBody, SidecarServiceRouter,
};
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    CreateSessionParams, Message, MessageBlock, MessageExt, MessageView, SessionHandle,
    SessionResponse,
};
use context_management_contracts::session::{ForkError, ForkOptions, ForkOutcome};
use context_management_contracts::{session::service::SessionInfoGetEvent, session_slug};
use cordis_plugin_sdk::{DispatchMode, EventRouting};
use cordis_rs::Context;
use core_runtime_services::server_lifecycle::{ReloadRequested, ReloadScope, ReloadType};
use mcp_contracts::McpService;
use serde_json::Value;
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{collections::BTreeMap, path::PathBuf};

pub(crate) struct CoreSidecarServiceRouter {
    pub(crate) context: Context,
    reload_lock: Arc<tokio::sync::Mutex<()>>,
}

impl CoreSidecarServiceRouter {
    pub(crate) fn new(context: Context) -> Self {
        Self {
            context,
            reload_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
}

#[async_trait::async_trait]
impl SidecarServiceRouter for CoreSidecarServiceRouter {
    async fn call(&self, call: ServiceCall) -> Result<Value, ServiceErrorBody> {
        match call.method.as_str() {
            "promptAsync" => self.prompt_async(&call).await,
            "create" => self.create_session(&call).await,
            "session.fork" => self.fork_session(&call).await,
            "abort" => self.abort_session(&call).await,
            "session.messages" => self.session_messages(&call).await,
            "session.get" => self.session_get(&call).await,
            "command.list" => self.command_list(&call).await,
            "mcp.status" => self.mcp_status(&call).await,
            "skill.list" => self.skill_list(&call).await,
            "server.reload" => self.server_reload(&call).await,
            method => Err(method_not_offered(method)),
        }
    }
}

impl CoreSidecarServiceRouter {
    async fn prompt_async(&self, call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let session_id = call_session_id(call)?;
        let prompt = call
            .args
            .get("prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_args("prompt"))?
            .to_owned();
        let agent = optional_string(&call.args, "agent");
        let priority = optional_string(&call.args, "priority");
        let session_id_owned = session_id.to_owned();
        if priority.as_deref() == Some("now") {
            let runtime = self
                .context
                .get::<AgentRuntimeService>()
                .map_err(service_unavailable)?;
            let abort_session = SessionId::from(session_id_owned.clone());
            let receipt = runtime
                .call_async(
                    move |runtime, _| async move { runtime.api.abort(&abort_session).await },
                )
                .await
                .map_err(service_unavailable)?;
            receipt.map_err(agent_error)?;
        }
        let runtime = self
            .context
            .get::<AgentRuntimeService>()
            .map_err(service_unavailable)?;
        let mut options = AgentOptions::new(AgentId::new(session_id_owned.clone()), "main");
        if let Some(agent) = agent {
            options.agent_type = agent;
        }
        let mut request = RunAgentRequest::new(
            SessionId::from(session_id_owned),
            Prompt::text(prompt),
            options,
        );
        request.steer = Some(prompt_is_steer(
            priority.as_deref(),
            optional_bool(&call.args, "queued").unwrap_or(false),
        ));
        let receipt = runtime
            .call_async(move |runtime, _| async move { runtime.api.run_agent(request).await })
            .await
            .map_err(service_unavailable)?;
        let receipt = receipt.map_err(agent_error)?;
        serde_json::to_value(receipt).map_err(encode_error)
    }

    async fn session_messages(&self, call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let session_id = SessionId::from(call_session_id(call)?.to_owned());
        let sessions = self
            .context
            .get::<SessionService>()
            .map_err(service_unavailable)?;
        let view: MessageView = sessions
            .call(move |service, _| service.api.get_session_messages(&session_id, None))
            .map_err(service_unavailable)?
            .map_err(session_error)?;
        let session_id = call_session_id(call)?;
        let data = view
            .messages
            .iter()
            .filter(|message| !message.head().is_mute)
            .filter_map(|message| public_message(session_id, message))
            .collect::<Vec<_>>();
        Ok(serde_json::json!({
            "data": data,
            "cursor": {"previous": Value::Null, "next": Value::Null},
        }))
    }

    async fn session_get(&self, call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let session_id = SessionId::from(call_session_id(call)?.to_owned());
        let sessions = self
            .context
            .get::<SessionService>()
            .map_err(service_unavailable)?;
        let response: SessionResponse = sessions
            .call_async(move |service, _| async move {
                let session_id = session_id.clone();
                service.api.get_session(&session_id).await
            })
            .await
            .map_err(service_unavailable)?
            .map_err(session_error)?;
        let terminal = session_response_json(&response);
        let context = self.context.with_event_routing(EventRouting::Broadcast);
        match context
            .waterfall::<SessionInfoGetEvent, _, _>(
                session_response_json(&response),
                move |body| async move { Ok::<_, cordis_plugin_sdk::CallbackError>(body) },
            )
            .await
        {
            Ok(body) => Ok(body),
            Err(error) => {
                tracing::warn!(
                    target: "extension_sidecar_sdk",
                    { "error.type" = super::event_dispatch_error_type(&error) },
                    "session_info_get_waterfall_failed"
                );
                Ok(terminal)
            }
        }
    }

    async fn command_list(&self, call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let directory = optional_string(&call.args, "directory")
            .or_else(|| call.ctx.cwd.clone())
            .map(PathBuf::from);
        let catalog = self
            .context
            .get::<CommandCatalogService>()
            .map_err(service_unavailable)?;
        let commands = catalog
            .call(move |service, _| service.list_at(directory.as_deref()))
            .map_err(service_unavailable)?
            .map_err(command_error)?;
        let data = commands
            .into_iter()
            .map(|command| {
                serde_json::json!({
                    "name": command.name,
                    "description": command.description,
                })
            })
            .collect::<Vec<_>>();
        Ok(Value::Array(data))
    }

    async fn skill_list(&self, call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let directory = optional_string(&call.args, "directory")
            .or_else(|| call.ctx.cwd.clone())
            .map(PathBuf::from);
        let catalog = self
            .context
            .get::<SkillCatalogService>()
            .map_err(service_unavailable)?;
        let data: Vec<Value> = catalog
            .call(move |service, _| {
                let mut data = Vec::new();
                for summary in service.list_at(directory.as_deref())? {
                    let definition = service.get(&summary.name)?;
                    data.push(serde_json::json!({
                        "name": summary.name,
                        "description": summary.description,
                        "location": summary.path,
                        "content": definition.content,
                        "userInvocable": summary.invocable_by_user(),
                        "source": "skill",
                    }));
                }
                Ok::<_, skill_command_contracts::ExtensionError>(data)
            })
            .map_err(service_unavailable)?
            .map_err(skill_error)?;
        Ok(Value::Array(data))
    }

    async fn mcp_status(&self, _call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let mcp = self
            .context
            .get::<McpService>()
            .map_err(service_unavailable)?;
        let statuses = mcp
            .call_async(move |service, _| async move { service.servers().await })
            .await
            .map_err(service_unavailable)?
            .map_err(mcp_error)?;
        let mut result = serde_json::Map::new();
        for status in statuses {
            result.insert(
                status.name.clone(),
                serde_json::json!({
                    "status": format!("{:?}", status.state).to_lowercase(),
                    "error": status.error,
                    "scope": format!("{:?}", status.scope).to_lowercase(),
                    "transport": status.transport.map(|transport| format!("{:?}", transport).to_lowercase()),
                    "configPath": status.config_path,
                }),
            );
        }
        Ok(Value::Object(result))
    }

    async fn create_session(&self, call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let title = optional_string(&call.args, "title");
        let mut params = BTreeMap::new();
        if let Some(title) = title {
            params.insert("title".to_owned(), serde_json::json!(title));
        }
        let directory = optional_string(&call.args, "directory").map(PathBuf::from);
        let disable_persistence = optional_bool(&call.args, "disablePersistence").unwrap_or(false);
        let sessions = self
            .context
            .get::<SessionService>()
            .map_err(service_unavailable)?;
        let handle: SessionHandle = sessions
            .call_async(move |sessions, _| async move {
                sessions
                    .api
                    .create_session(CreateSessionParams {
                        cwd: directory,
                        disable_persistence,
                        params,
                        ..CreateSessionParams::default()
                    })
                    .await
            })
            .await
            .map_err(service_unavailable)?
            .map_err(session_error)?;
        Ok(serde_json::json!({"sessionID": handle.context.session_id.as_str()}))
    }

    async fn fork_session(&self, call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let session_id = SessionId::from(call_session_id(call)?);
        let title = optional_string(&call.args, "title");
        let disable_persistence = optional_bool(&call.args, "disablePersistence").unwrap_or(false);
        let sessions = self
            .context
            .get::<SessionService>()
            .map_err(service_unavailable)?;
        let outcome: ForkOutcome = sessions
            .call_async(move |sessions, _| async move {
                sessions
                    .api
                    .fork_session(
                        &session_id,
                        ForkOptions {
                            custom_title: title,
                            disable_persistence,
                            ..ForkOptions::default()
                        },
                    )
                    .await
            })
            .await
            .map_err(service_unavailable)?
            .map_err(fork_error)?;
        Ok(serde_json::json!({
            "sessionID": outcome.session_id.as_str(),
            "path": outcome.path.map(|path| path.to_string_lossy().into_owned()),
            "mode": format!("{:?}", outcome.mode).to_lowercase(),
        }))
    }

    async fn abort_session(&self, call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let session_id = call_session_id(call)?;
        let runtime = self
            .context
            .get::<AgentRuntimeService>()
            .map_err(service_unavailable)?;
        let receipt = runtime
            .call_async(move |runtime, _| async move {
                runtime.api.abort(&SessionId::from(session_id)).await
            })
            .await
            .map_err(service_unavailable)?;
        let receipt = receipt.map_err(agent_error)?;
        serde_json::to_value(receipt).map_err(encode_error)
    }

    async fn server_reload(&self, call: &ServiceCall) -> Result<Value, ServiceErrorBody> {
        let Ok(_guard) = self.reload_lock.try_lock() else {
            return Err(reload_conflict());
        };
        let scope = reload_scope(
            optional_string(&call.args, "scope")
                .as_deref()
                .unwrap_or("all"),
        )?;
        let targets = requested_reload_targets(&call.args)?;
        let directory = optional_string(&call.args, "directory")
            .or_else(|| call.ctx.cwd.clone())
            .map(PathBuf::from);
        let workspace = optional_string(&call.args, "workspace");
        let context = self.context.with_event_routing(EventRouting::Broadcast);
        let reload_id = next_reload_id();
        let mut results = BTreeMap::new();
        for target in targets {
            let dispatch = context.events().dispatch::<ReloadRequested>(
                DispatchMode::Parallel,
                ReloadRequested {
                    reload_id: reload_id.clone(),
                    scope,
                    target,
                    directory: directory.clone(),
                    workspace: workspace.clone(),
                },
            );
            let collected = match dispatch {
                Ok(dispatch) => dispatch.collect().await,
                Err(error) => Err(error),
            };
            let outputs = collected.map_err(service_unavailable)?;
            let mut success: u64 = 0;
            let mut failed: u64 = 0;
            let mut errors = Vec::new();
            if outputs.is_empty() {
                failed = 1;
                errors.push(format!(
                    "reload participant unavailable: {}",
                    target.as_str()
                ));
            } else {
                for output in outputs {
                    success = success.saturating_add(output.success);
                    failed = failed.saturating_add(output.failed);
                    errors.extend(output.errors);
                }
            }
            results.insert(
                target.as_str().to_owned(),
                serde_json::json!({"success": success, "failed": failed, "errors": errors}),
            );
        }
        Ok(serde_json::json!({"results": results}))
    }
}

fn prompt_is_steer(priority: Option<&str>, queued: bool) -> bool {
    !queued && priority != Some("later")
}

fn call_session_id(call: &ServiceCall) -> Result<&str, ServiceErrorBody> {
    call.args
        .get("sessionID")
        .or_else(|| call.args.get("sessionId"))
        .and_then(Value::as_str)
        .or(Some(call.ctx.session_id.as_str()))
        .filter(|session_id| !session_id.is_empty())
        .ok_or_else(|| invalid_args("sessionID"))
}

fn optional_string(args: &Value, field: &str) -> Option<String> {
    args.get(field).and_then(Value::as_str).map(str::to_owned)
}

fn optional_bool(args: &Value, field: &str) -> Option<bool> {
    args.get(field).and_then(Value::as_bool)
}

fn session_response_json(item: &SessionResponse) -> Value {
    let time = &item.info.time;
    let mut time_json = serde_json::json!({
        "created": time.created.map(|millis| millis as f64).unwrap_or_default(),
    });
    if let Some(updated) = time.updated {
        time_json["updated"] = serde_json::json!(updated as f64);
    }
    if let Some(archived) = time
        .archived
        .as_deref()
        .and_then(|millis| millis.parse::<f64>().ok())
    {
        time_json["archived"] = serde_json::json!(archived);
    }
    let mut value = serde_json::json!({
        "id": item.info.id.to_string(),
        "slug": session_slug(item.info.id.as_str()),
        "directory": item.info.directory.to_string_lossy(),
        "projectID": item.info.project_id,
        "version": item.info.version.clone().unwrap_or_default(),
        "time": time_json,
        "title": item.title.clone().unwrap_or_default(),
        "tag": item.tag,
        "metadata": item.metadata,
        "fileSize": item.file_size,
        "messageCount": item.message_count,
    });
    if let Some(parent) = item.info.parent_id.as_ref() {
        value["parentID"] = serde_json::json!(parent.to_string());
    }
    if let Some(parent_type) = item.info.parent_type {
        value["parentType"] = serde_json::json!(parent_type_name(parent_type));
    }
    value
}

fn parent_type_name(
    parent_type: context_management_contracts::session::ParentType,
) -> &'static str {
    match parent_type {
        context_management_contracts::session::ParentType::Root => "root",
        context_management_contracts::session::ParentType::ForkRoot => "fork_root",
        context_management_contracts::session::ParentType::Parent => "parent",
    }
}

fn next_reload_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default();
    format!("sdk-reload-{nanos}")
}

fn reload_scope(value: &str) -> Result<ReloadScope, ServiceErrorBody> {
    match value {
        "user" => Ok(ReloadScope::User),
        "project" => Ok(ReloadScope::Project),
        "all" => Ok(ReloadScope::All),
        _ => Err(invalid_args("scope")),
    }
}

fn requested_reload_targets(args: &Value) -> Result<Vec<ReloadType>, ServiceErrorBody> {
    let Some(raw) = args.get("types").and_then(Value::as_array) else {
        return Ok(ReloadType::ALL.to_vec());
    };
    if raw.is_empty() {
        return Err(invalid_args("types"));
    }
    let mut targets = Vec::new();
    for value in raw {
        let Some(name) = value.as_str() else {
            return Err(invalid_args("types"));
        };
        let Some(target) = reload_target(name) else {
            return Err(invalid_args("types"));
        };
        targets.push(target);
    }
    targets.sort_by_key(|target| {
        ReloadType::ALL
            .iter()
            .position(|item| item == target)
            .unwrap_or_default()
    });
    targets.dedup();
    if targets.is_empty() {
        return Err(invalid_args("types"));
    }
    Ok(targets)
}

fn reload_target(value: &str) -> Option<ReloadType> {
    match value {
        "skills" => Some(ReloadType::Skills),
        "commands" => Some(ReloadType::Commands),
        "agents" => Some(ReloadType::Agents),
        "extensions" => Some(ReloadType::Extensions),
        "mcp" => Some(ReloadType::Mcp),
        "plugins" => Some(ReloadType::Plugins),
        _ => None,
    }
}

fn public_message(session_id: &str, message: &Message) -> Option<Value> {
    if matches!(
        message,
        Message::System(_) | Message::CompactBoundary(_) | Message::RevertBoundary(_)
    ) {
        return None;
    }
    let head = message.head();
    let created = created_millis(&head.timestamp);
    let role = match message {
        Message::Assistant(_) => "assistant",
        _ => "user",
    };
    let info = serde_json::json!({
        "id": head.id.0,
        "sessionID": session_id,
        "role": role,
        "time": {"created": created},
        "modelID": "",
        "providerID": "",
        "agent": "",
    });
    let parts = message_parts(session_id, head.id.0.as_str(), message, created);
    Some(serde_json::json!({"info": info, "parts": parts}))
}

fn message_parts(
    session_id: &str,
    message_id: &str,
    message: &Message,
    created: f64,
) -> Vec<Value> {
    if let Some(provider) = message.provider() {
        if let Some(text) = provider.content.as_str() {
            return vec![text_part(session_id, message_id, 0, text, created)];
        }
        return Vec::new();
    }
    message
        .blocks()
        .iter()
        .enumerate()
        .map(|(index, block)| public_part(session_id, message_id, index, block, created))
        .collect()
}

fn public_part(
    session_id: &str,
    message_id: &str,
    index: usize,
    block: &MessageBlock,
    created: f64,
) -> Value {
    let id = format!("{message_id}-{index}");
    match block {
        MessageBlock::Text { text } => text_part(session_id, message_id, index, text, created),
        MessageBlock::Thinking { thinking } => serde_json::json!({
            "type": "reasoning",
            "id": id,
            "sessionID": session_id,
            "messageID": message_id,
            "text": thinking,
            "time": {"start": created, "end": created},
        }),
        MessageBlock::ToolUse { id, name, input } => serde_json::json!({
            "type": "tool",
            "id": id,
            "sessionID": session_id,
            "messageID": message_id,
            "callID": id,
            "tool": name,
            "state": {
                "status": "pending",
                "input": input,
                "raw": input.to_string(),
            },
        }),
        MessageBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => {
            let mut state = serde_json::json!({
                "status": if *is_error { "error" } else { "completed" },
                "input": {},
                "title": "",
                "metadata": {},
                "time": {"start": created, "end": created},
            });
            let output = match content {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            if *is_error {
                state["error"] = Value::String(output);
            } else {
                state["output"] = Value::String(output);
            }
            serde_json::json!({
                "type": "tool",
                "id": id,
                "sessionID": session_id,
                "messageID": message_id,
                "callID": tool_use_id,
                "tool": "",
                "state": state,
            })
        }
        MessageBlock::Image { value } | MessageBlock::Document { value } => serde_json::json!({
            "type": "file",
            "id": id,
            "sessionID": session_id,
            "messageID": message_id,
            "source": value,
        }),
    }
}

fn text_part(session_id: &str, message_id: &str, index: usize, text: &str, created: f64) -> Value {
    serde_json::json!({
        "type": "text",
        "id": format!("{message_id}-{index}"),
        "sessionID": session_id,
        "messageID": message_id,
        "text": text,
        "time": {"start": created, "end": created},
    })
}

fn created_millis(timestamp: &str) -> f64 {
    time::OffsetDateTime::parse(timestamp, &time::format_description::well_known::Rfc3339)
        .map(|value| {
            let seconds = value.unix_timestamp() as f64;
            let millis = f64::from(value.millisecond());
            seconds * 1000.0 + millis
        })
        .unwrap_or_default()
}

fn invalid_args(field: &str) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.invalid_args".to_owned(),
        message: format!("{field} is required"),
        detail: None,
    }
}

fn method_not_offered(method: &str) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.not_offered".to_owned(),
        message: format!("sdk.{method} is not offered"),
        detail: None,
    }
}

fn reload_conflict() -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.conflict".to_owned(),
        message: "reload already in progress".to_owned(),
        detail: None,
    }
}

fn service_unavailable(error: impl std::fmt::Display) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.unavailable".to_owned(),
        message: "Core service is unavailable".to_owned(),
        detail: Some(error.to_string()),
    }
}

fn encode_error(error: serde_json::Error) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.invalid_result".to_owned(),
        message: "Core result could not be encoded".to_owned(),
        detail: Some(error.to_string()),
    }
}

fn session_error(error: context_management_contracts::session::SessionError) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.invalid_result".to_owned(),
        message: "session request failed".to_owned(),
        detail: Some(format!("{error:?}")),
    }
}

fn fork_error(error: ForkError) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.invalid_result".to_owned(),
        message: "session fork failed".to_owned(),
        detail: Some(format!("{error:?}")),
    }
}

fn agent_error(error: AgentError) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "agent.request_failed".to_owned(),
        message: "agent request failed".to_owned(),
        detail: Some(format!("{error:?}")),
    }
}

fn command_error(error: skill_command_contracts::ExtensionError) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.invalid_result".to_owned(),
        message: "command list failed".to_owned(),
        detail: Some(format!("{error:?}")),
    }
}

fn skill_error(error: skill_command_contracts::ExtensionError) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.invalid_result".to_owned(),
        message: "skill list failed".to_owned(),
        detail: Some(format!("{error:?}")),
    }
}

fn mcp_error(error: mcp_contracts::McpError) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.invalid_result".to_owned(),
        message: "mcp status failed".to_owned(),
        detail: Some(format!("{error:?}")),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/service/runtime_plugins/extension_sidecar_sdk/tests.rs"]
mod tests;
