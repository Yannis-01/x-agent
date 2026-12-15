//! hook-management 对任务 hook 管线的桥接：实现共享 `TaskHooks` 并发布
//! `TaskHooksService`，tool-task-list 在创建后上报前 / 完成提交前消费裁决。
use crate::hooks::HooksHandle;
use hook_management_contracts::{CodeAgentHooks, ExecuteCodeAgentHookRequest};
use std::time::Duration;
use task_list_contracts::{HookFuture, HookOutcome, TaskHooks, TaskRecord};

const TASK_HOOK_BUDGET: Duration = Duration::from_secs(10);

/// 把 TaskCreated/TaskCompleted 转成声明式 hook 管线请求并带回 blocking 裁决。
pub(super) struct TaskHookBridge {
    pub engine: HooksHandle,
}

impl TaskHookBridge {
    async fn run(
        &self,
        event: &str,
        session: &str,
        task: &TaskRecord,
        agent: Option<&str>,
    ) -> HookOutcome {
        let request = ExecuteCodeAgentHookRequest {
            invocation_id: None,
            recheck: None,
            hook_name: event.to_owned(),
            cwd: self
                .engine
                .0
                .session_cwd(session)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| ".".into())),
            session_id: session.to_owned(),
            input: serde_json::json!({
                "task_id": task.id,
                "subject": task.subject,
                "description": task.description,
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
        match self.engine.execute(request).await {
            Ok(batch) => HookOutcome {
                blocking_errors: batch.blocking_errors,
            },
            Err(error) => HookOutcome {
                blocking_errors: vec![error.to_string()],
            },
        }
    }
}

impl TaskHooks for TaskHookBridge {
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
