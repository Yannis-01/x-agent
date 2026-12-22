//! `Workflow` 工具的集成测试：三种来源、优先级与错误码。

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use codeagent_plugin_execution_plans::workflow::api::service::WorkflowService;
use codeagent_plugin_execution_plans::workflow::api::tool::{
    SubagentGuard, WORKFLOW_TOOL, run, run_checked, run_with_caller,
};
use codeagent_plugin_execution_plans::workflow::execution::admission::Quota;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest, CallerIdentity,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    RegistrationRequest, RunEventSink, TaskRegistrar,
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use workflow_contracts::{DiscoveryRoot, WorkflowSource};

const SCRIPT: &str = "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\nconst value = await agent('a')\nreturn value";

const META: &str =
    "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\n";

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
    callers: Mutex<Vec<Option<CallerIdentity>>>,
}

impl FakeDispatcher {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            callers: Mutex::new(Vec::new()),
        })
    }
}

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.callers.lock().unwrap().push(request.caller.clone());
        Ok(Value::String(request.prompt))
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("codeagent-wf-tool-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn service(dir: &std::path::Path) -> WorkflowService {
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

#[test]
fn tool_name_is_stable() {
    assert_eq!(WORKFLOW_TOOL, "Workflow");
}

#[test]
fn inline_script_runs_and_reports_the_result() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let value = run(&service, &json!({ "script": SCRIPT })).expect("tool result");
    assert_eq!(value["status"], "completed");
    assert_eq!(value["agents"], 1);
    assert_eq!(value["result"], "a");
    assert!(value["runId"].as_str().is_some());
}

#[test]
fn missing_workflow_name_is_reported() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let failure = run(&service, &json!({ "name": "missing" })).expect_err("not found");
    assert_eq!(failure.code, "workflow_not_found");
}

#[test]
fn script_path_reads_the_file() {
    let dir = TempDir::new();
    let scripts = dir.path().join("scripts");
    fs::create_dir_all(&scripts).expect("scripts dir");
    let script = scripts.join("file.js");
    fs::write(&script, SCRIPT).expect("write script");
    let service = service(dir.path());
    let value =
        run(&service, &json!({ "scriptPath": script.to_string_lossy() })).expect("tool result");
    assert_eq!(value["status"], "completed");
}

#[test]
fn script_path_outside_storage_is_rejected() {
    let dir = TempDir::new();
    let outer = std::env::temp_dir().join(format!("codeagent-wf-outside-{}", uuid::Uuid::new_v4()));
    let script = outer.join("file.js");
    fs::create_dir_all(&outer).expect("outer dir");
    fs::write(&script, SCRIPT).expect("write script");
    let service = service(dir.path());
    let failure = run(&service, &json!({ "scriptPath": script.to_string_lossy() }))
        .expect_err("outside scriptPath");
    assert_eq!(failure.code, "workflow_invalid_input");
    let _ = fs::remove_dir_all(&outer);
}

#[test]
fn named_workflow_returns_a_started_receipt() {
    let dir = TempDir::new();
    fs::write(dir.path().join("demo.js"), SCRIPT).expect("write script");
    let service = service(dir.path());
    let value = run(&service, &json!({ "name": "demo" })).expect("started");
    assert_eq!(value["status"], "running");
    assert_eq!(value["name"], "demo");
    let run_id = value["runId"].as_str().expect("run id").to_owned();

    for _ in 0..200 {
        if let Ok(detail) = service.detail(&run_id)
            && detail.status
                == codeagent_plugin_execution_plans::workflow::runs::state::RunStatus::Completed
        {
            assert_eq!(detail.result, Some(Value::String("a".to_owned())));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the started workflow did not complete");
}

#[test]
fn inline_script_receives_args() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let source = format!("{META}return args.x");
    let value =
        run(&service, &json!({ "script": source, "args": { "x": 3 } })).expect("tool result");
    assert_eq!(value["status"], "completed");
    assert_eq!(value["result"], 3);
}

#[test]
fn tool_propagates_the_caller_to_subagent_dispatch() {
    let dir = TempDir::new();
    let dispatcher = FakeDispatcher::new();
    let service = WorkflowService::new(
        dir.path(),
        vec![DiscoveryRoot::new(WorkflowSource::Project, dir.path())],
        Arc::new(FakeRegistrar),
        Arc::new(FakeSink),
        dispatcher.clone(),
        Quota::default(),
        None,
    );
    let source = format!("{META}const value = await agent('a'); return value");
    let caller = CallerIdentity::new("session-3", "main-3");
    let value = run_with_caller(&service, &json!({ "script": source }), Some(&caller))
        .expect("tool result");
    assert_eq!(value["status"], "completed");
    let callers = dispatcher.callers.lock().unwrap();
    assert!(callers.iter().any(|seen| {
        seen.as_ref()
            .is_some_and(|seen| seen.session_id == "session-3" && seen.agent_id == "main-3")
    }));
}

#[test]
fn subagent_sessions_hide_the_workflow_tool() {
    use codeagent_plugin_execution_plans::workflow::api::tool::workflow_tool_visible;
    assert!(workflow_tool_visible("main"));
    assert!(!workflow_tool_visible("subagent"));
}

/// 测试用的子代理判定端口。
struct FakeGuard {
    subagent: Result<bool, String>,
}

impl SubagentGuard for FakeGuard {
    fn is_subagent<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
        let result = self.subagent.clone();
        Box::pin(async move { result })
    }
}

#[test]
fn subagent_callers_are_denied_before_running() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let caller = CallerIdentity::new("session-1", "main-1");
    let guard = FakeGuard { subagent: Ok(true) };
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let failure = runtime
        .block_on(run_checked(
            &service,
            &json!({ "script": format!("{META}return 1") }),
            Some(&caller),
            Some(&guard),
        ))
        .expect_err("subagent caller must be denied");
    assert_eq!(failure.code, "workflow_nested_not_allowed");
}

#[test]
fn main_callers_run_when_the_guard_says_no() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let caller = CallerIdentity::new("session-1", "main-1");
    let guard = FakeGuard {
        subagent: Ok(false),
    };
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let value = runtime
        .block_on(run_checked(
            &service,
            &json!({ "script": format!("{META}return 1") }),
            Some(&caller),
            Some(&guard),
        ))
        .expect("main caller runs");
    assert_eq!(value["status"], "completed");
}

#[test]
fn unresolvable_callers_are_denied() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let caller = CallerIdentity::new("session-1", "main-1");
    let guard = FakeGuard {
        subagent: Err("session unavailable".to_owned()),
    };
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let failure = runtime
        .block_on(run_checked(
            &service,
            &json!({ "script": format!("{META}return 1") }),
            Some(&caller),
            Some(&guard),
        ))
        .expect_err("unresolved caller must be denied");
    assert_eq!(failure.code, "workflow_caller_unresolved");
}

#[test]
fn unknown_fields_are_rejected() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let failure =
        run(&service, &json!({ "script": SCRIPT, "extra": 1 })).expect_err("unknown field");
    assert_eq!(failure.code, "workflow_invalid_input");
}

#[test]
fn one_source_is_required() {
    let dir = TempDir::new();
    let service = service(dir.path());
    let failure = run(&service, &json!({})).expect_err("missing source");
    assert_eq!(failure.code, "workflow_invalid_input");
}

#[test]
fn script_path_wins_over_script() {
    let dir = TempDir::new();
    let scripts = dir.path().join("scripts");
    fs::create_dir_all(&scripts).expect("scripts dir");
    let script = scripts.join("named.js");
    fs::write(&script, SCRIPT).expect("write script");
    let service = service(dir.path());
    let value = run(
        &service,
        &json!({
            "script": "interface Broken {}\nreturn 1",
            "scriptPath": script.to_string_lossy()
        }),
    )
    .expect("tool result");
    assert_eq!(value["status"], "completed");
}
