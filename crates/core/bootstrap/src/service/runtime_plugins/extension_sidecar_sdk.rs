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
};
use context_management_contracts::session::{ForkError, ForkOptions, ForkOutcome};
use cordis_rs::Context;
use mcp_contracts::McpService;
use serde_json::Value;
use skill_command_contracts::CommandCatalogService;
use std::{collections::BTreeMap, path::PathBuf};

pub(crate) struct CoreSidecarServiceRouter {
    pub(crate) context: Context,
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
            "command.list" => self.command_list(&call).await,
            "mcp.status" => self.mcp_status(&call).await,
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
        let request = RunAgentRequest::new(
            SessionId::from(session_id_owned),
            Prompt::text(prompt),
            options,
        );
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
        } => serde_json::json!({
            "type": "tool",
            "id": id,
            "sessionID": session_id,
            "messageID": message_id,
            "callID": tool_use_id,
            "tool": "",
            "state": {
                "status": if *is_error { "error" } else { "completed" },
                "input": {},
                "output": content,
                "title": "",
                "metadata": {},
                "time": {"start": created, "end": created},
            },
        }),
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

fn mcp_error(error: mcp_contracts::McpError) -> ServiceErrorBody {
    ServiceErrorBody {
        code: "service.invalid_result".to_owned(),
        message: "mcp status failed".to_owned(),
        detail: Some(format!("{error:?}")),
    }
}
