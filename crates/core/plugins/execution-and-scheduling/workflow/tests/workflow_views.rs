//! 查询视图的集成测试：模板列表、运行列表与运行详情。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use codeagent_plugin_execution_plans::workflow::api::views::{detail, list_runs, templates};
use codeagent_plugin_execution_plans::workflow::discovery::discover;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    AcceptanceInput, RegistrationRequest, RunEventSink, TaskRegistrar,
};
use codeagent_plugin_execution_plans::workflow::runs::progress::ProgressEntry;
use codeagent_plugin_execution_plans::workflow::runs::runner::run;
use codeagent_plugin_execution_plans::workflow::runs::state::RunStatus;
use serde_json::Value;
use workflow_contracts::{DiscoveryRoot, WorkflowSource};

const SCRIPT: &str = "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\nlog('hello')\nconst value = await agent('a')\nreturn value";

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

struct FakeDispatcher;

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        Ok(Value::String(request.prompt))
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("codeagent-wf-views-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, name: &str, content: &str) {
        fs::write(self.path.join(name), content).expect("write script");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_once(directory: &Path, run_id: &str, now_ms: u64) {
    let input = AcceptanceInput {
        run_id,
        name: "demo",
        description: "demo run",
        source: SCRIPT,
        directory,
        now_ms,
        session_id: None,
    };
    run(input, &FakeRegistrar, &FakeSink, Arc::new(FakeDispatcher)).expect("run completes");
}

#[test]
fn templates_show_meta_and_source() {
    let dir = TempDir::new();
    dir.write("demo.js", SCRIPT);
    let roots = [DiscoveryRoot::new(WorkflowSource::Project, dir.path())];
    let scripts = discover(&roots);
    let templates = templates(&scripts);
    assert_eq!(templates.len(), 1);
    assert_eq!(templates[0].name, "demo");
    assert_eq!(templates[0].description, "演示");
    assert_eq!(templates[0].phases, ["执行"]);
    assert_eq!(templates[0].source, WorkflowSource::Project);
}

#[test]
fn list_missing_directory_is_empty() {
    let missing = std::env::temp_dir().join(format!("codeagent-wf-none-{}", uuid::Uuid::new_v4()));
    assert!(list_runs(&missing).expect("list").is_empty());
}

#[test]
fn list_skips_directories_without_snapshot() {
    let dir = TempDir::new();
    fs::create_dir_all(dir.path().join("junk")).expect("create junk dir");
    assert!(list_runs(dir.path()).expect("list").is_empty());
}

#[test]
fn run_list_and_detail_after_run() {
    let dir = TempDir::new();
    run_once(dir.path(), "run-1", 1);

    let summaries = list_runs(dir.path()).expect("list runs");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].run_id, "run-1");
    assert_eq!(summaries[0].status, RunStatus::Completed);
    assert_eq!(summaries[0].agent_count, 1);

    let detail = detail(dir.path(), "run-1").expect("detail");
    assert_eq!(detail.run_id, "run-1");
    assert_eq!(detail.status, RunStatus::Completed);
    assert_eq!(detail.phases, ["执行"]);
    assert_eq!(detail.agents.len(), 1);
    assert_eq!(detail.logs, ["hello"]);
    assert_eq!(detail.result, Some(Value::String("a".to_owned())));
    assert!(!detail.journal.is_empty());
    assert!(detail.progress.iter().any(|entry| matches!(
        entry,
        ProgressEntry::Phase { title, .. } if title == "执行"
    )));
    assert!(
        detail
            .progress
            .iter()
            .any(|entry| matches!(entry, ProgressEntry::Agent { .. }))
    );
}

#[test]
fn runs_are_listed_newest_first() {
    let dir = TempDir::new();
    run_once(dir.path(), "run-1", 1);
    run_once(dir.path(), "run-2", 5);
    let summaries = list_runs(dir.path()).expect("list runs");
    let run_ids: Vec<_> = summaries
        .iter()
        .map(|summary| summary.run_id.as_str())
        .collect();
    assert_eq!(run_ids, ["run-2", "run-1"]);
}

#[test]
fn detail_missing_run_errors() {
    let dir = TempDir::new();
    assert!(detail(dir.path(), "missing").is_err());
}
