//! Runs the declarative hook pipeline for the task tools.
//!
//! `TaskCreated` and `TaskCompleted` are observer events on the host bus, so a
//! dispatch cannot return their blocking verdict. The hook service itself
//! exposes the pipeline as a request/response call; this adapter uses that so
//! a blocking hook reaches the tool that triggered it.

use std::sync::Arc;

use hook_management_contracts::{
    ExecuteCodeAgentHookRequest, HookBatchResult, services::CodeAgentHooksService,
};
use task_list_contracts::TaskRecord;

use crate::tools::HookFuture;

/// The hook pipeline reached through the published `CodeAgentHooksService`.
pub struct CordisTaskHooks {
    hooks: Arc<CodeAgentHooksService>,
}

impl CordisTaskHooks {
    pub fn new(hooks: Arc<CodeAgentHooksService>) -> Self {
        Self { hooks }
    }

    async fn run(
        &self,
        event: &str,
        session: &str,
        task: &TaskRecord,
        agent: Option<&str>,
    ) -> crate::tools::HookOutcome {
        let request = ExecuteCodeAgentHookRequest {
            invocation_id: None,
            recheck: None,
            hook_name: event.to_owned(),
            cwd: std::env::current_dir().unwrap_or_else(|_| ".".into()),
            session_id: session.to_owned(),
            input: serde_json::json!({
                "task_id": task.id,
                "subject": task.subject,
                "description": task.description,
                // 旧 CodeAgent hook schema 键（task_subject/task_description/teammate_name），
                // 与 subject/description/agent_name 并存，保证旧脚本无感。
                "task_subject": task.subject,
                "task_description": task.description,
                "teammate_name": agent,
                "hook_event_name": event,
                "agent_name": agent,
                "team_name": None::<&str>,
            }),
            managed: false,
            decision_only: false,
            budget: TASK_HOOK_BUDGET,
            non_interactive: true,
        };
        let result = match self.hooks.0.execute(request).await {
            Ok(result) => result,
            Err(error) => {
                return crate::tools::HookOutcome {
                    blocking_errors: vec![error.to_string()],
                };
            }
        };
        outcome(&result)
    }
}

/// Hook budget of the task tools, matching the task list design.
const TASK_HOOK_BUDGET: std::time::Duration = std::time::Duration::from_secs(10 * 60);

impl crate::tools::TaskHooks for CordisTaskHooks {
    fn created<'a>(
        &'a self,
        session: &'a str,
        task: &'a TaskRecord,
        agent: Option<&'a str>,
    ) -> HookFuture<'a> {
        Box::pin(async move { self.run("TaskCreated", session, task, agent).await })
    }

    fn completed<'a>(
        &'a self,
        session: &'a str,
        task: &'a TaskRecord,
        agent: Option<&'a str>,
    ) -> HookFuture<'a> {
        Box::pin(async move { self.run("TaskCompleted", session, task, agent).await })
    }
}

/// Blocking verdict of one hook batch.
fn outcome(result: &HookBatchResult) -> crate::tools::HookOutcome {
    crate::tools::HookOutcome {
        blocking_errors: result.blocking_errors.clone(),
    }
}
