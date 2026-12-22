//! 子代理派发适配器的集成测试：选项映射、调用方身份与同步结果。

use std::sync::{Arc, Mutex};

use codeagent_plugin_execution_plans::workflow::adapters::subagent_dispatch::SubagentDispatcher;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest, CallerIdentity,
};
use core_contracts::{AgentId, SessionId};
use serde_json::{Value, json};
use subagent_contracts::SubagentError;
use subagent_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, DispatchResult, InheritedResult, IsolationMode,
    Subagent, SyncResult,
};

/// 只实现派发的假端口：记录入参与调用方，返回固定内容。
struct FakeSubagent {
    seen: Mutex<Vec<(DispatchInput, CallerContext)>>,
    content: Option<String>,
    silent: bool,
}

impl FakeSubagent {
    fn new(content: Option<&str>, silent: bool) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            content: content.map(str::to_owned),
            silent,
        })
    }
}

impl Subagent for FakeSubagent {
    fn dispatch<'a>(
        &'a self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>> {
        self.seen.lock().unwrap().push((input, caller));
        let content = self.content.clone();
        let silent = self.silent;
        Box::pin(async move {
            if silent {
                Ok(DispatchResult::Inherited(InheritedResult {
                    agent_id: AgentId::new("child"),
                    task_id: None,
                    workspace_path: None,
                    workspace_branch: None,
                }))
            } else {
                Ok(DispatchResult::Sync(SyncResult {
                    content,
                    ..Default::default()
                }))
            }
        })
    }

    fn terminate<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<subagent_contracts::subagent::TerminateResult, SubagentError>> {
        unused()
    }

    fn resume_stopped<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<subagent_contracts::subagent::ResumeResult, SubagentError>> {
        unused()
    }

    fn send_message<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<subagent_contracts::subagent::SubagentMessageResult, SubagentError>>
    {
        unused()
    }

    fn query_recovery_candidates<'a>(
        &'a self,
        _parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<subagent_contracts::subagent::RecoveryCandidate>, SubagentError>>
    {
        unused()
    }

    fn batch_recover<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<subagent_contracts::subagent::RecoveryPipelineResult, SubagentError>>
    {
        unused()
    }

    fn get_subagent_result<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<subagent_contracts::subagent::SubagentResult, SubagentError>> {
        unused()
    }

    fn wait_subagents<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_ids: &'a [AgentId],
        _timeout: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Vec<subagent_contracts::subagent::SubagentResult>, SubagentError>>
    {
        unused()
    }

    fn list_subagents<'a>(
        &'a self,
        _parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<subagent_contracts::subagent::SubagentTask>, SubagentError>> {
        unused()
    }
}

fn unused<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T, SubagentError>> {
    Box::pin(async {
        Err(SubagentError::Internal {
            detail: "unused".to_owned(),
        })
    })
}

fn adapter(fake: Arc<FakeSubagent>, runtime: &tokio::runtime::Runtime) -> SubagentDispatcher {
    SubagentDispatcher::new(fake, runtime.handle().clone())
}

fn caller() -> Option<CallerIdentity> {
    Some(CallerIdentity::new("session-1", "main-1"))
}

#[test]
fn maps_options_and_returns_sync_content() {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let fake = FakeSubagent::new(Some("child result"), false);
    let dispatcher = adapter(fake.clone(), &runtime);
    let value = dispatcher
        .dispatch(AgentRequest {
            prompt: "do it".to_owned(),
            options: json!({
                "subagentType": "general",
                "isolation": "worktree",
                "maxTurns": 3,
            }),
            caller: caller(),
        })
        .expect("dispatch");
    assert_eq!(value, Value::String("child result".to_owned()));

    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen[0].0.task_prompt, "do it");
    assert_eq!(seen[0].0.agent_type.as_deref(), Some("general"));
    assert_eq!(seen[0].0.isolation, Some(IsolationMode::Worktree));
    assert_eq!(seen[0].0.max_turns, Some(3));
    assert_eq!(seen[0].1.session_id, SessionId::new("session-1"));
    assert_eq!(seen[0].1.agent_id, AgentId::new("main-1"));
}

#[test]
fn rejects_non_synchronous_results() {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let fake = FakeSubagent::new(Some("ignored"), true);
    let dispatcher = adapter(fake, &runtime);
    let error = dispatcher
        .dispatch(AgentRequest {
            prompt: "do it".to_owned(),
            options: Value::Null,
            caller: caller(),
        })
        .expect_err("non-sync form");
    assert!(error.contains("synchronously"));
}

#[test]
fn structured_content_is_parsed_when_schema_is_requested() {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let fake = FakeSubagent::new(Some(r#"{"summary":"ok","items":[]}"#), false);
    let dispatcher = adapter(fake, &runtime);
    let value = dispatcher
        .dispatch(AgentRequest {
            prompt: "do it".to_owned(),
            options: json!({ "schema": { "type": "object", "required": ["summary"] } }),
            caller: caller(),
        })
        .expect("structured dispatch");
    assert_eq!(value, json!({ "summary": "ok", "items": [] }));
}

#[test]
fn non_json_structured_content_fails() {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let fake = FakeSubagent::new(Some("not json"), false);
    let dispatcher = adapter(fake, &runtime);
    let error = dispatcher
        .dispatch(AgentRequest {
            prompt: "do it".to_owned(),
            options: json!({ "schema": { "type": "object" } }),
            caller: caller(),
        })
        .expect_err("invalid structured content");
    assert!(error.contains("structured JSON"));
}

#[test]
fn empty_structured_content_fails() {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let fake = FakeSubagent::new(None, false);
    let dispatcher = adapter(fake, &runtime);
    let error = dispatcher
        .dispatch(AgentRequest {
            prompt: "do it".to_owned(),
            options: json!({ "schema": { "type": "object" } }),
            caller: caller(),
        })
        .expect_err("no structured content");
    assert!(error.contains("no structured content"));
}

#[test]
fn empty_content_becomes_null() {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let fake = FakeSubagent::new(None, false);
    let dispatcher = adapter(fake, &runtime);
    let value = dispatcher
        .dispatch(AgentRequest {
            prompt: "do it".to_owned(),
            options: Value::Null,
            caller: caller(),
        })
        .expect("dispatch");
    assert_eq!(value, Value::Null);
}
