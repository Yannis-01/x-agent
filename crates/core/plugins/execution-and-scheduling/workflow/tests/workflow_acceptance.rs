//! 受理流程的集成测试：顺序、拒绝与落盘产物。
//!
//! 用假的登记端口与事件出口，验证"先脚本快照、再校验、再登记、再运行快照与
//! 归档"的固定顺序；测试目录在系统临时目录下，析构时删除。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use codeagent_plugin_execution_plans::workflow::contract::TYPESCRIPT;
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    AcceptanceInput, RegistrationRequest, Rejection, RunEventSink, TaskRegistrar, accept,
};
use codeagent_plugin_execution_plans::workflow::runs::journal::{self, JournalEvent};
use codeagent_plugin_execution_plans::workflow::runs::snapshot;

const VALID: &str = "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\nreturn 1";

/// 假的任务登记端口：记录请求并按预设返回。
struct FakeRegistrar {
    calls: Mutex<Vec<RegistrationRequest>>,
    result: Result<String, String>,
}

impl FakeRegistrar {
    fn accepting(task_id: &str) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            result: Ok(task_id.to_owned()),
        }
    }

    fn rejecting(reason: &str) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            result: Err(reason.to_owned()),
        }
    }

    fn calls(&self) -> Vec<RegistrationRequest> {
        self.calls.lock().expect("lock calls").clone()
    }
}

impl TaskRegistrar for FakeRegistrar {
    fn register(&self, request: &RegistrationRequest) -> Result<String, String> {
        self.calls.lock().expect("lock calls").push(request.clone());
        self.result.clone()
    }
}

/// 假的事件出口：记录 `task.started` 的三元组。
#[derive(Default)]
struct FakeSink {
    events: Mutex<Vec<(String, String, String)>>,
}

impl FakeSink {
    fn events(&self) -> Vec<(String, String, String)> {
        self.events.lock().expect("lock events").clone()
    }
}

impl RunEventSink for FakeSink {
    fn run_started(&self, run_id: &str, name: &str, task_id: &str) {
        self.events.lock().expect("lock events").push((
            run_id.to_owned(),
            name.to_owned(),
            task_id.to_owned(),
        ));
    }
}

/// 测试用临时目录：唯一后缀 + 析构清理。
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("codeagent-wf-accept-{}", uuid::Uuid::new_v4()));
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

fn input<'a>(
    directory: &'a Path,
    run_id: &'a str,
    name: &'a str,
    source: &'a str,
) -> AcceptanceInput<'a> {
    AcceptanceInput {
        run_id,
        name,
        description: "demo run",
        source,
        directory,
        now_ms: 1,
        session_id: None,
    }
}

#[test]
fn valid_run_is_accepted_and_persisted() {
    let dir = TempDir::new();
    let registrar = FakeRegistrar::accepting("task-1");
    let sink = FakeSink::default();
    let accepted = accept(input(dir.path(), "run-1", "demo", VALID), &registrar, &sink)
        .expect("accept valid run");

    assert_eq!(accepted.run_id, "run-1");
    assert_eq!(accepted.task_id, "task-1");
    assert!(accepted.script_snapshot.is_file());
    assert!(accepted.snapshot.is_file());
    assert!(accepted.journal.is_file());
    assert_eq!(registrar.calls().len(), 1);

    let state = snapshot::read_snapshot(&accepted.snapshot).expect("read snapshot");
    assert_eq!(state.run_id, "run-1");
    assert_eq!(state.name, "demo");
    assert_eq!(state.task_id.as_deref(), Some("task-1"));

    let events = journal::read(&accepted.journal).expect("read journal");
    assert_eq!(
        events,
        [JournalEvent::RunStarted {
            run_id: "run-1".to_owned(),
            name: "demo".to_owned(),
        }]
    );
    assert_eq!(
        sink.events(),
        [("run-1".to_owned(), "demo".to_owned(), "task-1".to_owned())]
    );
}

#[test]
fn invalid_script_keeps_snapshot_and_skips_registration() {
    let dir = TempDir::new();
    let registrar = FakeRegistrar::accepting("task-1");
    let sink = FakeSink::default();
    let source = "interface Broken {}\nreturn 1";
    let rejection = accept(
        input(dir.path(), "run-1", "demo", source),
        &registrar,
        &sink,
    )
    .expect_err("invalid script must be rejected");

    let diagnostics = match rejection {
        Rejection::InvalidScript(diagnostics) => diagnostics,
        other => panic!("unexpected rejection: {other:?}"),
    };
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == TYPESCRIPT)
    );
    assert!(registrar.calls().is_empty());
    assert!(sink.events().is_empty());
    let run_dir = dir.path().join("run-1");
    assert!(
        run_dir.join("script.js").is_file(),
        "script snapshot must be kept"
    );
    assert!(
        !run_dir.join("run.json").exists(),
        "no run snapshot for a rejected script"
    );
    assert!(!run_dir.join("journal.jsonl").exists());
}

#[test]
fn registration_failure_keeps_script_snapshot_only() {
    let dir = TempDir::new();
    let registrar = FakeRegistrar::rejecting("task runtime unavailable");
    let sink = FakeSink::default();
    let rejection = accept(input(dir.path(), "run-1", "demo", VALID), &registrar, &sink)
        .expect_err("registration failure must reject");

    assert!(matches!(rejection, Rejection::RegistrationFailed(_)));
    assert!(sink.events().is_empty());
    let run_dir = dir.path().join("run-1");
    assert!(run_dir.join("script.js").is_file());
    assert!(!run_dir.join("run.json").exists());
}

#[test]
fn accepted_paths_live_under_the_run_directory() {
    let dir = TempDir::new();
    let registrar = FakeRegistrar::accepting("task-9");
    let sink = FakeSink::default();
    let accepted =
        accept(input(dir.path(), "run-9", "demo", VALID), &registrar, &sink).expect("accept");
    let run_dir = dir.path().join("run-9");
    assert!(accepted.script_snapshot.starts_with(&run_dir));
    assert!(accepted.snapshot.starts_with(&run_dir));
    assert!(accepted.journal.starts_with(&run_dir));
}
