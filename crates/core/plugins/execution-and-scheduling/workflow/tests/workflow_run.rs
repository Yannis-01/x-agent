//! 运行状态机、归档与快照的集成测试。
//!
//! 只通过公开接口验证迁移规则与文件行为；测试目录建在系统临时目录下，析构时删除。

use std::fs;
use std::path::{Path, PathBuf};

use codeagent_plugin_execution_plans::workflow::runs::journal::{self, JournalEvent};
use codeagent_plugin_execution_plans::workflow::runs::snapshot::{self, RunOutput};
use codeagent_plugin_execution_plans::workflow::runs::state::{AgentStatus, RunState, RunStatus};

/// 测试用临时目录：唯一后缀 + 析构清理。
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("codeagent-wf-{tag}-{}", uuid::Uuid::new_v4()));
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

#[test]
fn new_run_starts_running() {
    let state = RunState::new("run-1", "demo", 1);
    assert_eq!(state.status, RunStatus::Running);
    assert!(!state.status.is_terminal());
    assert!(state.ended_at_ms.is_none());
    assert!(state.agents.is_empty());
}

#[test]
fn agent_lifecycle_reaches_completed() {
    let mut state = RunState::new("run-1", "demo", 1);
    let agent_id = state.enqueue_agent(Some("step-a".to_owned()), "步骤 A");
    assert_eq!(state.agent(&agent_id).unwrap().status, AgentStatus::Queued);
    state.start_agent(&agent_id).expect("start");
    assert_eq!(state.agent(&agent_id).unwrap().status, AgentStatus::Running);
    state.complete_agent(&agent_id).expect("complete");
    assert_eq!(
        state.agent(&agent_id).unwrap().status,
        AgentStatus::Completed
    );
    assert!(state.agent(&agent_id).unwrap().status.is_terminal());
}

#[test]
fn failed_agent_can_be_retried() {
    let mut state = RunState::new("run-1", "demo", 1);
    let agent_id = state.enqueue_agent(None, "步骤");
    state.start_agent(&agent_id).expect("start");
    state.fail_agent(&agent_id, "boom").expect("fail");
    assert_eq!(
        state.agent(&agent_id).unwrap().error.as_deref(),
        Some("boom")
    );
    state.retry_agent(&agent_id).expect("retry");
    let agent = state.agent(&agent_id).unwrap();
    assert_eq!(agent.status, AgentStatus::Queued);
    assert_eq!(agent.attempts, 1);
    assert!(agent.error.is_none());
}

#[test]
fn invalid_agent_transitions_are_rejected() {
    let mut state = RunState::new("run-1", "demo", 1);
    let agent_id = state.enqueue_agent(None, "步骤");
    assert!(
        state.complete_agent(&agent_id).is_err(),
        "queued cannot complete"
    );
    state.start_agent(&agent_id).expect("start");
    assert!(
        state.start_agent(&agent_id).is_err(),
        "running cannot start"
    );
    state.complete_agent(&agent_id).expect("complete");
    assert!(
        state.skip_agent(&agent_id).is_err(),
        "completed cannot skip"
    );
    assert!(
        state.retry_agent(&agent_id).is_err(),
        "completed cannot retry"
    );
    assert!(state.start_agent("missing").is_err(), "unknown agent");
}

#[test]
fn run_finishes_only_once() {
    let mut state = RunState::new("run-1", "demo", 1);
    state
        .finish(RunStatus::Completed, 2, None)
        .expect("first finish");
    assert_eq!(state.status, RunStatus::Completed);
    assert_eq!(state.ended_at_ms, Some(2));
    assert!(state.finish(RunStatus::Failed, 3, None).is_err());
}

#[test]
fn abort_marks_run_stopped() {
    let mut state = RunState::new("run-1", "demo", 1);
    state.abort(5).expect("abort");
    assert_eq!(state.status, RunStatus::Stopped);
    assert!(state.status.is_terminal());
    assert!(state.abort(6).is_err());
}

#[test]
fn skipping_an_agent_keeps_run_running() {
    let mut state = RunState::new("run-1", "demo", 1);
    let agent_id = state.enqueue_agent(None, "步骤");
    state.skip_agent(&agent_id).expect("skip");
    assert_eq!(state.status, RunStatus::Running);
    assert_eq!(state.agent(&agent_id).unwrap().status, AgentStatus::Skipped);
}

#[test]
fn journal_roundtrips_in_order() {
    let dir = TempDir::new("journal");
    let path = dir.path().join("journal.jsonl");
    let events = [
        JournalEvent::RunStarted {
            run_id: "run-1".to_owned(),
            name: "demo".to_owned(),
        },
        JournalEvent::AgentQueued {
            agent_id: "agent-1".to_owned(),
            key: Some("step-a".to_owned()),
            label: "步骤 A".to_owned(),
        },
        JournalEvent::AgentStarted {
            agent_id: "agent-1".to_owned(),
        },
        JournalEvent::RunFinished {
            status: RunStatus::Completed,
        },
    ];
    for event in &events {
        journal::append(&path, event).expect("append");
    }
    assert_eq!(journal::read(&path).expect("read"), events);
}

#[test]
fn snapshot_roundtrips_and_is_overwritten() {
    let dir = TempDir::new("snapshot");
    let path = dir.path().join("run.json");
    let mut state = RunState::new("run-1", "demo", 1);
    state.enqueue_agent(None, "步骤");
    snapshot::write_snapshot(&path, &state).expect("write snapshot");
    assert_eq!(
        snapshot::read_snapshot(&path).expect("read snapshot"),
        state
    );

    state.abort(9).expect("abort");
    snapshot::write_snapshot(&path, &state).expect("overwrite snapshot");
    assert_eq!(snapshot::read_snapshot(&path).expect("read again"), state);
    assert!(
        !dir.path().join("run.tmp").exists(),
        "temporary file must be removed"
    );
}

#[test]
fn output_is_written_once_and_overwritten() {
    let dir = TempDir::new("output");
    let path = dir.path().join("output.json");
    let first = RunOutput {
        run_id: "run-1".to_owned(),
        name: "demo".to_owned(),
        status: RunStatus::Completed,
        result: Some(serde_json::json!({ "ok": true })),
        error: None,
        logs: Vec::new(),
    };
    snapshot::write_output(&path, &first).expect("write output");
    let second = RunOutput {
        run_id: "run-2".to_owned(),
        name: "demo".to_owned(),
        status: RunStatus::Failed,
        result: None,
        error: Some("boom".to_owned()),
        logs: Vec::new(),
    };
    snapshot::write_output(&path, &second).expect("overwrite output");
    let content = fs::read_to_string(&path).expect("read output");
    assert!(content.contains("run-2"));
    assert!(!content.contains("run-1"));
    assert!(!dir.path().join("output.tmp").exists());
}
