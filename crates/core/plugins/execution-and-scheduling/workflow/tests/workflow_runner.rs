//! 端到端运行（单元级）的集成测试：受理、执行、归档、快照与输出。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    AcceptanceInput, RegistrationRequest, Rejection, RunEventSink, TaskRegistrar,
};
use codeagent_plugin_execution_plans::workflow::runs::journal::{self, JournalEvent};
use codeagent_plugin_execution_plans::workflow::runs::runner::{RunError, run};
use codeagent_plugin_execution_plans::workflow::runs::state::{AgentStatus, RunStatus};
use serde_json::Value;

const META: &str =
    "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\n";

struct FakeRegistrar;

impl TaskRegistrar for FakeRegistrar {
    fn register(&self, _request: &RegistrationRequest) -> Result<String, String> {
        Ok("task-1".to_owned())
    }
}

struct FakeSink {
    events: Mutex<Vec<String>>,
}

impl FakeSink {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }
}

impl RunEventSink for FakeSink {
    fn run_started(&self, run_id: &str, _name: &str, task_id: &str) {
        self.events
            .lock()
            .expect("lock events")
            .push(format!("{run_id}:{task_id}"));
    }
}

struct FakeDispatcher {
    calls: AtomicUsize,
    fail: bool,
}

impl FakeDispatcher {
    fn new(fail: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            fail,
        })
    }
}

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            return Err("dispatch failed".to_owned());
        }
        Ok(Value::String(request.prompt))
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("codeagent-wf-runner-{}", uuid::Uuid::new_v4()));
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

fn accept_input<'a>(dir: &'a Path, source: &'a str) -> AcceptanceInput<'a> {
    AcceptanceInput {
        run_id: "run-1",
        name: "demo",
        description: "demo run",
        source,
        directory: dir,
        now_ms: 1,
        session_id: None,
    }
}

#[test]
fn completes_run_and_writes_artifacts() {
    let dir = TempDir::new();
    let source = format!(
        "{META}const values = await parallel([() => agent('a'), () => agent('b')]); return values"
    );
    let dispatcher = FakeDispatcher::new(false);
    let sink = FakeSink::new();
    let completed = run(
        accept_input(dir.path(), &source),
        &FakeRegistrar,
        &sink,
        dispatcher.clone(),
    )
    .expect("run completes");

    assert_eq!(completed.state.status, RunStatus::Completed);
    assert_eq!(completed.outcome.result, serde_json::json!(["a", "b"]));
    assert_eq!(completed.state.agents.len(), 2);
    assert!(
        completed
            .state
            .agents
            .iter()
            .all(|agent| agent.status == AgentStatus::Completed)
    );
    assert_eq!(dispatcher.calls.load(Ordering::SeqCst), 2);
    assert_eq!(sink.events.lock().unwrap().as_slice(), ["run-1:task-1"]);

    let events = journal::read(&completed.accepted.journal).expect("read journal");
    assert_eq!(
        events.first(),
        Some(&JournalEvent::RunStarted {
            run_id: "run-1".to_owned(),
            name: "demo".to_owned(),
        })
    );
    assert_eq!(
        events.last(),
        Some(&JournalEvent::RunFinished {
            status: RunStatus::Completed,
        })
    );

    let output = fs::read_to_string(&completed.accepted.output).expect("read output");
    assert!(output.contains("\"status\":\"completed\""));
    assert!(output.contains("\"run_id\":\"run-1\""));
}

#[test]
fn execution_failure_marks_run_failed() {
    let dir = TempDir::new();
    let source = format!("{META}await agent('boom'); return 1");
    let dispatcher = FakeDispatcher::new(true);
    let sink = FakeSink::new();
    let error = run(
        accept_input(dir.path(), &source),
        &FakeRegistrar,
        &sink,
        dispatcher,
    )
    .expect_err("execution must fail");
    assert!(matches!(error, RunError::Execution(_)));

    let output =
        fs::read_to_string(dir.path().join("run-1").join("output.json")).expect("read output");
    assert!(output.contains("\"status\":\"failed\""));
}

#[test]
fn rejected_script_does_not_execute() {
    let dir = TempDir::new();
    let source = "interface Broken {}\nreturn 1";
    let dispatcher = FakeDispatcher::new(false);
    let sink = FakeSink::new();
    let error = run(
        accept_input(dir.path(), source),
        &FakeRegistrar,
        &sink,
        dispatcher.clone(),
    )
    .expect_err("invalid script must be rejected");
    assert!(matches!(
        error,
        RunError::Rejected(Rejection::InvalidScript(_))
    ));
    assert_eq!(dispatcher.calls.load(Ordering::SeqCst), 0);
    assert!(!dir.path().join("run-1").join("output.json").exists());
}

#[test]
fn agent_records_carry_failure_detail() {
    let dir = TempDir::new();
    let source = format!("{META}const values = await parallel([() => agent('a')]); return values");
    let dispatcher = FakeDispatcher::new(true);
    let sink = FakeSink::new();
    let completed = run(
        accept_input(dir.path(), &source),
        &FakeRegistrar,
        &sink,
        dispatcher,
    )
    .expect("parallel turns failure into null");
    assert_eq!(completed.state.status, RunStatus::Completed);
    assert_eq!(completed.state.agents.len(), 1);
    assert_eq!(completed.state.agents[0].status, AgentStatus::Failed);
    assert!(completed.state.agents[0].error.is_some());
    assert_eq!(completed.outcome.result, serde_json::json!([null]));
}
