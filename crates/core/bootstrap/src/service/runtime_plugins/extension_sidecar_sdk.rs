//! Core-side implementation of the four SDK calls offered to extensions.

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentOptions, Prompt, RunAgentRequest,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_compatibility_plugin_host_manager::{
    ServiceCall, ServiceErrorBody, SidecarServiceRouter,
};
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{CreateSessionParams, SessionHandle};
use context_management_contracts::session::{ForkError, ForkOptions, ForkOutcome};
use cordis_rs::Context;
use serde_json::Value;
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
        let runtime = self
            .context
            .get::<AgentRuntimeService>()
            .map_err(service_unavailable)?;
        let request = RunAgentRequest::new(
            SessionId::from(session_id),
            Prompt::text(prompt),
            AgentOptions::default(),
        );
        let receipt = runtime
            .call_async(move |runtime, _| async move { runtime.api.run_agent(request).await })
            .await
            .map_err(service_unavailable)?;
        let receipt = receipt.map_err(agent_error)?;
        serde_json::to_value(receipt).map_err(encode_error)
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
