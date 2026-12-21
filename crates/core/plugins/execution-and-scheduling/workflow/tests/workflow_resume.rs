//! 续跑（前缀复用）的集成测试：执行器复用与服务门面。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use codeagent_plugin_execution_plans::workflow::api::service::{ServiceError, WorkflowService};
use codeagent_plugin_execution_plans::workflow::execution::admission::Quota;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest, ExecutionConfig, execute_with_config,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    RegistrationRequest, RunEventSink, TaskRegistrar,
};
use codeagent_plugin_execution_plans::workflow::runs::resume::{AgentFingerprint, ReusableResult};
use codeagent_plugin_execution_plans::workflow::runs::snapshot;
use codeagent_plugin_execution_plans::workflow::runs::state::{AgentState, RunState, RunStatus};
use serde_json::{Value, json};
use workflow_contracts::{DiscoveryRoot, WorkflowSource};

const META: &str =
    "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\n";

struct FakeDispatcher {
    calls: AtomicUsize,
}

impl FakeDispatcher {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Value::String(request.prompt))
    }
}

fn reuse(prompt: &str, options: &str, args: &str, value: Value) -> ReusableResult {
    ReusableResult {
        fingerprint: AgentFingerprint::new(prompt, options, args),
        value,
    }
}

fn config(reuse: Vec<ReusableResult>, args_json: &str) -> ExecutionConfig {
    ExecutionConfig {
        reuse,
        args_json: args_json.to_owned(),
        ..ExecutionConfig::default()
    }
}

#[test]
fn matching_prefix_is_reused_without_dispatch() {
    let dispatcher = FakeDispatcher::new();
    let source = format!("{META}return await agent('a')");
    let outcome = execute_with_config(
        &source,
        dispatcher.clone(),
        config(vec![reuse("a", "null", "", json!(7))], ""),
    )
    .expect("script result");
    assert_eq!(outcome.result, json!(7));
    assert_eq!(dispatcher.calls(), 0);
    assert_eq!(outcome.agents.len(), 1);
    assert!(outcome.agents[0].reused);
}

#[test]
fn mismatch_dispatches_the_agent() {
    let dispatcher = FakeDispatcher::new();
    let source = format!("{META}return await agent('b')");
    let outcome = execute_with_config(
        &source,
        dispatcher.clone(),
        config(vec![reuse("a", "null", "", json!(7))], ""),
    )
    .expect("script result");
    assert_eq!(outcome.result, Value::String("b".to_owned()));
    assert_eq!(dispatcher.calls(), 1);
    assert!(!outcome.agents[0].reused);
}

#[test]
fn prefix_reuses_until_the_first_mismatch() {
    let dispatcher = FakeDispatcher::new();
    let source = format!("{META}await agent('a'); await agent('c'); return 1");
    let outcome = execute_with_config(
        &source,
        dispatcher.clone(),
        config(
            vec![
                reuse("a", "null", "", json!(1)),
                reuse("b", "null", "", json!(2)),
            ],
            "",
        ),
    )
    .expect("script result");
    assert_eq!(
        dispatcher.calls(),
        1,
        "only the mismatching call dispatches"
    );
    assert!(outcome.agents[0].reused);
    assert!(!outcome.agents[1].reused);
}

#[test]
fn run_args_must_match_for_reuse() {
    let dispatcher = FakeDispatcher::new();
    let source = format!("{META}return await agent('a')");
    let outcome = execute_with_config(
        &source,
        dispatcher.clone(),
        config(vec![reuse("a", "null", "{\"x\":1}", json!(7))], "{\"x\":2}"),
    )
    .expect("script result");
    assert_eq!(dispatcher.calls(), 1);
    assert_eq!(outcome.result, Value::String("a".to_owned()));
}

struct FakeRegistrar;

impl TaskRegistrar for FakeRegistrar {
    fn register(&self, _request: &RegistrationRequest) -> Result<String, String> {
        Ok("task-1".to_owned())
    }
}

struct FakeSink;

impl RunEventSink for FakeSink {
    fn run_started(&self, _run_id: &str, _name: &str, _task_id: &str) {}
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("codeagent-wf-resume-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn service(dir: &Path, dispatcher: Arc<FakeDispatcher>) -> WorkflowService {
    WorkflowService::new(
        dir,
        vec![DiscoveryRoot::new(WorkflowSource::Project, dir)],
        Arc::new(FakeRegistrar),
        Arc::new(FakeSink),
        dispatcher,
        Quota::default(),
        None,
    )
}

#[test]
fn service_resume_reuses_the_previous_run() {
    let dir = TempDir::new();
    let dispatcher = FakeDispatcher::new();
    let service = service(dir.path(), dispatcher.clone());
    let source = format!("{META}const value = await agent('a'); return value");
    let first = service.run_source("demo", &source, 1).expect("first run");
    assert_eq!(dispatcher.calls(), 1);

    let resumed = service
        .resume(&first.accepted.run_id, 2)
        .expect("resumed run");
    assert_eq!(resumed.state.status, RunStatus::Completed);
    assert_eq!(resumed.outcome.result, Value::String("a".to_owned()));
    assert_eq!(
        dispatcher.calls(),
        1,
        "resume must not dispatch reused agents"
    );
    assert!(resumed.outcome.agents[0].reused);
}

#[test]
fn resume_rejects_a_running_source() {
    let dir = TempDir::new();
    let service = service(dir.path(), FakeDispatcher::new());
    let mut state = RunState::new("run-running", "demo", 1);
    state.agents.push(AgentState {
        agent_id: "a".to_owned(),
        key: None,
        label: "步骤".to_owned(),
        status: codeagent_plugin_execution_plans::workflow::runs::state::AgentStatus::Running,
        attempts: 0,
        error: None,
    });
    let run_dir = dir.path().join("run-running");
    fs::create_dir_all(&run_dir).expect("run dir");
    snapshot::write_snapshot(&run_dir.join("run.json"), &state).expect("snapshot");
    assert!(matches!(
        service.resume("run-running", 2),
        Err(ServiceError::Control(_))
    ));
}
