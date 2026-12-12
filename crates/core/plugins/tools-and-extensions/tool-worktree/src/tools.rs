//! Model-facing `EnterWorktree` and `ExitWorktree` tools delegating to `SessionWorktreeService`.

use context_management_contracts::session::service::SessionWorktreeService;
use context_management_contracts::session::session_worktree::{WorktreeError, WorktreeExitAction};
use cordis_plugin_sdk::ServiceRef;
use core_contracts::SessionId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolExecutionMode, ToolExecutor,
    ToolName, ToolRawOutput, ToolResult, ToolRuntimeError,
};

pub const ENTER_WORKTREE_TOOL_NAME: &str = "EnterWorktree";
pub const EXIT_WORKTREE_TOOL_NAME: &str = "ExitWorktree";

const ENTER_DESCRIPTION: &str = "Create a git worktree and switch the current session directory into it. \
Use the returned worktree_path for absolute file paths and explicitly select that directory in shell commands. \
Optionally provide a slug-safe name.";

const EXIT_DESCRIPTION: &str = "Exit the current session worktree and restore the original working \
directory. Requires action ('keep' or 'remove'); pass discard_changes=true to force remove a dirty worktree.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnterWorktreeInput {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExitWorktreeInput {
    action: String,
    #[serde(default)]
    discard_changes: bool,
}

pub struct WorktreeTools {
    session_worktree: ServiceRef<SessionWorktreeService>,
}

impl WorktreeTools {
    pub fn new(session_worktree: ServiceRef<SessionWorktreeService>) -> Self {
        Self { session_worktree }
    }

    fn parse<T: serde::de::DeserializeOwned>(
        name: &ToolName,
        arguments: &Value,
    ) -> Result<T, ToolRuntimeError> {
        serde_json::from_value(arguments.clone()).map_err(|error| ToolRuntimeError::InvalidInput {
            name: name.clone(),
            detail: error.to_string(),
        })
    }

    fn session_id(execution: &ToolExecution) -> Result<SessionId, ToolRuntimeError> {
        let caller_sid = execution
            .prepared()
            .context()
            .access()
            .caller()
            .session_id();
        if !caller_sid.as_str().is_empty() {
            return Ok(caller_sid.clone());
        }
        execution
            .prepared()
            .context()
            .request()
            .session_id
            .clone()
            .ok_or(ToolRuntimeError::Unavailable)
    }

    fn produced(value: Value) -> ToolBodyOutput {
        ToolBodyOutput::Produced(ToolRawOutput::new(value))
    }

    pub fn enter_definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(ENTER_WORKTREE_TOOL_NAME)?;
        let tool = Arc::clone(self);
        let executor_name = name.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = Arc::clone(&tool);
            let name = executor_name.clone();
            Box::pin(async move { tool.enter_worktree(name, execution).await })
        });
        Ok(ToolDefinition::new(
            name,
            ENTER_DESCRIPTION,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Optional worktree name (letters, digits, '.', '_', '-', '/')"
                    }
                }
            }),
            Vec::new(),
            Some(Arc::new(|_| Ok(ToolExecutionMode::Exclusive))),
            executor,
            Arc::new(|raw: &ToolRawOutput| {
                let is_error = raw
                    .value()
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Ok(ToolResult {
                    content: raw.value().to_string(),
                    structured: Some(raw.value().clone()),
                    is_error,
                    truncated: false,
                })
            }),
        )?
        .with_effect(ToolEffect::Mutating))
    }

    pub fn exit_definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(EXIT_WORKTREE_TOOL_NAME)?;
        let tool = Arc::clone(self);
        let executor_name = name.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = Arc::clone(&tool);
            let name = executor_name.clone();
            Box::pin(async move { tool.exit_worktree(name, execution).await })
        });
        Ok(ToolDefinition::new(
            name,
            EXIT_DESCRIPTION,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["keep", "remove"],
                        "description": "Whether to keep the worktree on disk or remove it"
                    },
                    "discard_changes": {
                        "type": "boolean",
                        "description": "Force removal even if there are local files or commits beyond the comparison revision"
                    }
                }
            }),
            Vec::new(),
            Some(Arc::new(|_| Ok(ToolExecutionMode::Exclusive))),
            executor,
            Arc::new(|raw: &ToolRawOutput| {
                let is_error = raw
                    .value()
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Ok(ToolResult {
                    content: raw.value().to_string(),
                    structured: Some(raw.value().clone()),
                    is_error,
                    truncated: false,
                })
            }),
        )?
        .with_effect(ToolEffect::Mutating))
    }

    async fn enter_worktree(
        &self,
        name: ToolName,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let session_id = Self::session_id(&execution)?;
        let input: EnterWorktreeInput =
            Self::parse(&name, execution.prepared().effective_arguments())?;
        let requested_name = input.name;
        let result = self
            .session_worktree
            .call_async(|svc, _| {
                let sid = session_id.clone();
                let req_name = requested_name.clone();
                async move { svc.api.create_worktree_session(&sid, req_name).await }
            })
            .await
            .map_err(|_| ToolRuntimeError::Unavailable)?;

        match result {
            Ok(session) => Ok(Self::produced(json!({
                "is_error": false,
                "worktree_path": session.persisted.worktree_path,
                "worktree_name": session.persisted.worktree_name,
                "worktree_branch": session.persisted.worktree_branch,
                "original_cwd": session.persisted.original_cwd,
                "original_branch": session.persisted.original_branch,
                "head_commit": session.persisted.original_head_commit,
                "hook_based": session.persisted.hook_based,
                "used_sparse_paths": session.used_sparse_paths,
                "creation_duration_ms": session.creation_duration_ms,
                "message": "Created and switched session into worktree."
            }))),
            Err(err) => Ok(Self::produced(json!({
                "is_error": true,
                "error": err.to_string(),
                "message": format!("Failed to enter worktree: {err}")
            }))),
        }
    }

    async fn exit_worktree(
        &self,
        name: ToolName,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let session_id = Self::session_id(&execution)?;
        let input: ExitWorktreeInput =
            Self::parse(&name, execution.prepared().effective_arguments())?;
        let action = match input.action.as_str() {
            "keep" => WorktreeExitAction::Keep,
            "remove" => WorktreeExitAction::Remove,
            other => {
                return Err(ToolRuntimeError::InvalidInput {
                    name,
                    detail: format!("invalid action '{other}', expected 'keep' or 'remove'"),
                });
            }
        };
        let discard = input.discard_changes;
        let result = self
            .session_worktree
            .call_async(|svc, _| {
                let sid = session_id.clone();
                async move { svc.api.exit_worktree(&sid, action, discard).await }
            })
            .await
            .map_err(|_| ToolRuntimeError::Unavailable)?;

        match result {
            Ok(resp) => Ok(Self::produced(json!({
                "is_error": false,
                "action": match resp.action {
                    WorktreeExitAction::Keep => "keep",
                    WorktreeExitAction::Remove => "remove",
                },
                "original_cwd": resp.original_cwd,
                "worktree_path": resp.worktree_path,
                "worktree_branch": resp.worktree_branch,
                "discarded_files": resp.discarded_files,
                "discarded_commits": resp.discarded_commits,
                "message": resp.message,
            }))),
            Err(WorktreeError::WriteConflict {
                changed_files,
                commits,
                worktree_branch,
            }) => Ok(Self::produced(json!({
                "is_error": true,
                "code": "write_conflict",
                "changed_files": changed_files,
                "commits": commits,
                "worktree_branch": worktree_branch,
                "message": format!(
                    "Worktree branch '{worktree_branch}' has {changed_files} local change(s) and {commits} commit(s) beyond the comparison revision. Use action='keep' to preserve the work. Only set discard_changes=true if you intend to discard it."
                )
            }))),
            Err(err) => Ok(Self::produced(json!({
                "is_error": true,
                "error": err.to_string(),
                "message": format!("Failed to exit worktree: {err}")
            }))),
        }
    }
}
