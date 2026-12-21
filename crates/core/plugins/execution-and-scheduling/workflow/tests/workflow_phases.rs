//! 阶段与日志事件的集成测试。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    AcceptanceInput, RegistrationRequest, RunEventSink, TaskRegistrar,
};
use codeagent_plugin_execution_plans::workflow::runs::journal::{self, JournalEvent};
use codeagent_plugin_execution_plans::workflow::runs::runner::run;
use serde_json::Value;

const META: &str = "export const meta = { name: 'demo', description: '演示', phases: [{ title: '规划' }, { title: '执行' }] }\n";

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
    fn dispatch(&self, _request: AgentRequest) -> Result<Value, String> {
        Ok(Value::Null)
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("codeagent-wf-phases-{}", uuid::Uuid::new_v4()));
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

fn run_script<'a>(
    directory: &'a Path,
    source: &'a str,
) -> codeagent_plugin_execution_plans::workflow::runs::runner::CompletedRun {
    let input = AcceptanceInput {
        run_id: "run-1",
        name: "demo",
        description: "demo run",
        source,
        directory,
        now_ms: 1,
        session_id: None,
    };
    run(input, &FakeRegistrar, &FakeSink, Arc::new(FakeDispatcher)).expect("run completes")
}

#[test]
fn phase_and_log_events_reach_the_journal() {
    let dir = TempDir::new();
    let source = format!(
        "{META}const value = await phase('规划', async () => {{ log('inner'); return 1; }}); phase('执行'); return value"
    );
    let completed = run_script(dir.path(), &source);
    let events = journal::read(&completed.accepted.journal).expect("read journal");
    assert!(events.contains(&JournalEvent::Log {
        message: "inner".to_owned()
    }));
    assert!(events.contains(&JournalEvent::PhaseEntered {
        title: "规划".to_owned()
    }));
    assert!(events.contains(&JournalEvent::PhaseCompleted {
        title: "规划".to_owned()
    }));
    assert!(events.contains(&JournalEvent::PhaseEntered {
        title: "执行".to_owned()
    }));
}

#[test]
fn run_state_phases_are_advanced() {
    let dir = TempDir::new();
    let source = format!("{META}await phase('规划', async () => 1); phase('执行'); return 1");
    let completed = run_script(dir.path(), &source);
    assert!(completed.state.phases[0].entered);
    assert!(completed.state.phases[0].completed);
    assert!(completed.state.phases[1].entered);
    assert!(!completed.state.phases[1].completed);
}

#[test]
fn phase_without_body_only_enters() {
    let dir = TempDir::new();
    let source = format!("{META}const previous = phase('执行'); return previous");
    let completed = run_script(dir.path(), &source);
    let events = journal::read(&completed.accepted.journal).expect("read journal");
    assert!(events.contains(&JournalEvent::PhaseEntered {
        title: "执行".to_owned()
    }));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, JournalEvent::PhaseCompleted { .. }))
    );
}

#[test]
fn logs_are_persisted_in_the_output() {
    let dir = TempDir::new();
    let source = format!("{META}log('hello'); return 1");
    let completed = run_script(dir.path(), &source);
    let output = fs::read_to_string(&completed.accepted.output).expect("read output");
    assert!(output.contains("\"hello\""));
    assert!(completed.outcome.logs.contains(&"hello".to_owned()));
}
