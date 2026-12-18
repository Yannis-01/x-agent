//! Workflow 门面的集成测试：模板/运行查询、按名称运行与控制动作。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use codeagent_plugin_execution_plans::workflow::api::service::{ServiceError, WorkflowService};
use codeagent_plugin_execution_plans::workflow::execution::admission::Quota;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    RegistrationRequest, RunEventSink, TaskRegistrar,
};
use codeagent_plugin_execution_plans::workflow::runs::journal::{self, JournalEvent};
use codeagent_plugin_execution_plans::workflow::runs::snapshot;
use codeagent_plugin_execution_plans::workflow::runs::state::{AgentStatus, RunState};
use serde_json::Value;
use workflow_contracts::{DiscoveryRoot, WorkflowSource};

const SCRIPT: &str = "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\nconst value = await agent('a')\nreturn value";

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

struct FakeDispatcher {
    calls: AtomicUsize,
}

impl FakeDispatcher {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }
}

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Value::String(request.prompt))
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("codeagent-wf-service-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, name: &str, content: &str) {
        fs::write(self.path.join(name), content).expect("write file");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn service(dir: &Path) -> WorkflowService {
    WorkflowService::new(
        dir,
        vec![DiscoveryRoot::new(WorkflowSource::Project, dir)],
        Arc::new(FakeRegistrar),
        Arc::new(FakeSink),
        FakeDispatcher::new(),
        Quota::default(),
        None,
    )
}

/// 在产物目录里手工造一个运行快照，供控制动作测试使用。
fn manual_run(dir: &Path, run_id: &str, agent_status: AgentStatus) -> String {
    let mut state = RunState::new(run_id, "demo", 1);
    state.task_id = Some("task-1".to_owned());
    let agent_id = state.enqueue_agent(None, "步驟");
    match agent_status {
        AgentStatus::Running => state.start_agent(&agent_id).expect("start"),
        AgentStatus::Failed => {
            state.start_agent(&agent_id).expect("start");
            state.fail_agent(&agent_id, "boom").expect("fail");
        }
        _ => {}
    }
    let run_dir = dir.join(run_id);
    fs::create_dir_all(&run_dir).expect("create run dir");
    snapshot::write_snapshot(&run_dir.join("run.json"), &state).expect("write snapshot");
    agent_id
}

#[test]
fn templates_and_runs_are_served() {
    let dir = TempDir::new();
    dir.write("demo.js", SCRIPT);
    let service = service(dir.path());
    assert_eq!(service.templates().len(), 1);

    let completed = service.run_named("demo", 1).expect("run named");
    let runs = service.runs().expect("runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id, completed.accepted.run_id);
    let detail = service.detail(&completed.accepted.run_id).expect("detail");
    assert_eq!(detail.name, "demo");
    assert_eq!(detail.agents.len(), 1);
}

#[test]
fn missing_workflow_is_reported() {
    let dir = TempDir::new();
    let service = service(dir.path());
    assert!(matches!(
        service.run_named("missing", 1),
        Err(ServiceError::NotFound(_))
    ));
    assert!(matches!(
        service.detail("missing"),
        Err(ServiceError::NotFound(_))
    ));
}

#[test]
fn skip_marks_a_running_agent() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let agent_id = manual_run(dir.path(), "run-skip", AgentStatus::Running);
    let outcome = service.skip("run-skip", &agent_id).expect("skip");
    assert_eq!(
        outcome.journal,
        JournalEvent::AgentSkipped {
            agent_id: agent_id.clone()
        }
    );
    let state = snapshot::read_snapshot(&dir.path().join("run-skip").join("run.json"))
        .expect("read snapshot");
    assert_eq!(state.agents[0].status, AgentStatus::Skipped);
}

#[test]
fn retry_marks_a_failed_agent_for_dispatch() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let agent_id = manual_run(dir.path(), "run-retry", AgentStatus::Failed);
    let outcome = service.retry("run-retry", &agent_id).expect("retry");
    assert!(outcome.dispatch_retry);
    let state = snapshot::read_snapshot(&dir.path().join("run-retry").join("run.json"))
        .expect("read snapshot");
    assert_eq!(state.agents[0].status, AgentStatus::Queued);
    assert_eq!(state.agents[0].attempts, 1);
    let events =
        journal::read(&dir.path().join("run-retry").join("journal.jsonl")).expect("read journal");
    assert!(events.contains(&JournalEvent::AgentQueued {
        agent_id,
        key: None,
        label: "步驟".to_owned(),
    }));
}

#[test]
fn abort_rejects_a_completed_run() {
    let dir = TempDir::new();
    dir.write("demo.js", SCRIPT);
    let service = service(dir.path());
    let completed = service.run_named("demo", 1).expect("run named");
    assert!(matches!(
        service.abort(&completed.accepted.run_id, 2),
        Err(ServiceError::Control(_))
    ));
}
