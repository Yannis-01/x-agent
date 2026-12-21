//! 文件型嵌套子运行的集成测试：根目录解析、参数注入与一层限制。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use codeagent_plugin_execution_plans::workflow::api::service::WorkflowService;
use codeagent_plugin_execution_plans::workflow::execution::admission::Quota;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    RegistrationRequest, RunEventSink, TaskRegistrar,
};
use codeagent_plugin_execution_plans::workflow::runs::state::RunStatus;
use serde_json::Value;
use workflow_contracts::{DiscoveryRoot, WorkflowSource};

const META: &str =
    "export const meta = { name: 'nested', description: '嵌套', phases: [{ title: '执行' }] }\n";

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
            std::env::temp_dir().join(format!("codeagent-wf-nested-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, name: &str, source: &str) {
        fs::write(self.path.join(name), source).expect("write script");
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
fn nested_script_runs_in_the_same_roots() {
    let dir = TempDir::new();
    dir.write(
        "child.js",
        &format!("{META}const value = await agent('child'); return value"),
    );
    let dispatcher = FakeDispatcher::new();
    let service = service(dir.path(), dispatcher.clone());
    let source = format!("{META}const value = await subWorkflow('child.js'); return value");
    let completed = service.run_source("parent", &source, 1).expect("run");
    assert_eq!(completed.state.status, RunStatus::Completed);
    assert_eq!(completed.outcome.result, Value::String("child".to_owned()));
    assert_eq!(dispatcher.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn nested_script_receives_run_args() {
    let dir = TempDir::new();
    dir.write("child.js", &format!("{META}return args.x"));
    let dispatcher = FakeDispatcher::new();
    let service = service(dir.path(), dispatcher);
    let source =
        format!("{META}const value = await subWorkflow('child.js', {{ x: 7 }}); return value");
    let completed = service.run_source("parent", &source, 1).expect("run");
    assert_eq!(completed.outcome.result, Value::from(7));
}

#[test]
fn nested_script_cannot_nest_again() {
    let dir = TempDir::new();
    dir.write(
        "child.js",
        &format!(
            "{META}try {{ await subWorkflow('child.js'); }} catch (error) {{ return 'denied'; }} return 'unexpected'"
        ),
    );
    let dispatcher = FakeDispatcher::new();
    let service = service(dir.path(), dispatcher);
    let source = format!("{META}return await subWorkflow('child.js')");
    let completed = service.run_source("parent", &source, 1).expect("run");
    assert_eq!(completed.outcome.result, Value::String("denied".to_owned()));
}

#[test]
fn missing_nested_script_is_reported() {
    let dir = TempDir::new();
    let dispatcher = FakeDispatcher::new();
    let service = service(dir.path(), dispatcher);
    let source = format!(
        "{META}try {{ await subWorkflow('missing.js'); return 'unexpected'; }} catch (error) {{ return 'missing'; }}"
    );
    let completed = service.run_source("parent", &source, 1).expect("run");
    assert_eq!(
        completed.outcome.result,
        Value::String("missing".to_owned())
    );
}
