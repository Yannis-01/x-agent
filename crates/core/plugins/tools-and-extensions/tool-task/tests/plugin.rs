//! The plugin registers both tools on the runtime, enforces session ownership
//! and withdraws the registrations when it retires.

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_task_jobs::plugin::jobs::TaskJobsRegistry;
use codeagent_plugin_tool_task::{TASK_OUTPUT_TOOL_NAME, TASK_STOP_TOOL_NAME};
use core_contracts::SessionId;
use serde_json::json;
use std::{path::Path, sync::Arc};
use support::mount;
use support::{RecordedCall, RecordingRegistry};
use task_jobs_contracts::{
    JobEvent, JobKind, JobSpec, OutputMode, TaskJobs, TaskJobsConfig, Terminal, Termination,
};
use tool_execution_contracts::{ToolCatalog, ToolName};

fn registry(dir: &Path) -> Arc<dyn TaskJobs> {
    Arc::new(TaskJobsRegistry::new(
        TaskJobsConfig {
            enabled: true,
            max_running_per_session: 2,
            output_limit: 1024,
            termination_grace: std::time::Duration::from_millis(100),
            output_root: dir.to_path_buf(),
        },
        Arc::new(|_: JobEvent| {}),
    ))
}

fn collecting_registry(
    dir: &Path,
    events: Arc<std::sync::Mutex<Vec<JobEvent>>>,
) -> Arc<dyn TaskJobs> {
    let sink = events;
    Arc::new(TaskJobsRegistry::new(
        TaskJobsConfig {
            enabled: true,
            max_running_per_session: 2,
            output_limit: 1024,
            termination_grace: std::time::Duration::from_millis(100),
            output_root: dir.to_path_buf(),
        },
        Arc::new(move |event| sink.lock().unwrap().push(event)),
    ))
}

fn spec(owner: &str, termination: Termination) -> JobSpec {
    JobSpec {
        kind: JobKind::Managed,
        label: "task under test".to_owned(),
        owner: SessionId::new(owner),
        parent_session_id: None,
        owning_turn: None,
        tool_call: None,
        attributes: Default::default(),
        is_resume: false,
        foreground: false,
        task_id: None,
        termination,
        cancel: None,
        output: OutputMode::Append,
        output_limit: None,
        liveness: Default::default(),
    }
}

/// TaskOutput 只读取任务状态，向权限插件登记豁免；TaskStop 会终止任务，不登记。
#[tokio::test]
async fn registers_only_task_output_as_permission_exempt_and_unregisters_on_retire() {
    let dir = tempfile::tempdir().unwrap();
    let exempt = RecordingRegistry::default();
    let mounted = support::mount_with(registry(dir.path()), Some(exempt.clone()))
        .await
        .unwrap();

    let registered = exempt.calls.lock().unwrap().clone();
    assert_eq!(
        registered,
        vec![RecordedCall::Register {
            source: codeagent_plugin_tool_task::PLUGIN_ID.to_owned(),
            tools: Some(vec!["TaskOutput".to_owned()]),
        }]
    );

    mounted.retire().await;
    let retired = exempt.calls.lock().unwrap().clone();
    assert_eq!(
        retired,
        vec![
            RecordedCall::Register {
                source: codeagent_plugin_tool_task::PLUGIN_ID.to_owned(),
                tools: Some(vec!["TaskOutput".to_owned()]),
            },
            RecordedCall::Unregister,
        ]
    );
}

#[tokio::test]
async fn registers_both_tools_and_reads_a_finished_task_of_the_same_session() {
    let dir = tempfile::tempdir().unwrap();
    let jobs = registry(dir.path());
    let id = jobs
        .start(
            spec("session-1", Termination::Unsupported),
            Box::new(|_| Ok(())),
        )
        .unwrap();
    jobs.append(&id, b"partial output").unwrap();
    jobs.finish(&id, Terminal::Completed, Some("done".to_owned()));

    let mounted = mount(jobs.clone()).await.unwrap();
    for name in [TASK_OUTPUT_TOOL_NAME, TASK_STOP_TOOL_NAME] {
        let visible = mounted
            .service
            .lookup(
                &ToolName::new(name).unwrap(),
                &mounted.context("session-1").access().clone(),
            )
            .unwrap();
        assert!(visible.is_some(), "{name} must be registered");
    }
    let output = mounted
        .call(
            TASK_OUTPUT_TOOL_NAME,
            json!({"task_id": id.as_str(), "block": false}),
            "session-1",
        )
        .await;
    assert_eq!(output["status"], "completed");
    assert_eq!(output["status_word"], "completed");
    assert_eq!(output["output"], "partial output");

    let stop = mounted
        .call(
            TASK_STOP_TOOL_NAME,
            json!({"task_id": id.as_str()}),
            "session-1",
        )
        .await;
    assert_eq!(stop["status"], "completed");
}

#[tokio::test]
async fn another_sessions_task_is_reported_as_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let jobs = registry(dir.path());
    let id = jobs
        .start(
            spec("session-1", Termination::Unsupported),
            Box::new(|_| Ok(())),
        )
        .unwrap();

    let mounted = mount(jobs.clone()).await.unwrap();
    let output = mounted
        .call(
            TASK_OUTPUT_TOOL_NAME,
            json!({"task_id": id.as_str(), "block": false}),
            "session-2",
        )
        .await;
    assert_eq!(output["status"], "not_found");
    let stop = mounted
        .call(
            TASK_STOP_TOOL_NAME,
            json!({"task_id": id.as_str()}),
            "session-2",
        )
        .await;
    assert_eq!(stop["status"], "not_found");
    // A foreign caller must not be able to stop the task through its guess.
    assert!(jobs.get(&id).is_some());
}

#[tokio::test]
async fn retirement_unregisters_both_tools() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = mount(registry(dir.path())).await.unwrap();
    let runtime = mounted.service.clone();
    let access = mounted.context("session-1").access().clone();
    mounted.retire().await;

    for name in [TASK_OUTPUT_TOOL_NAME, TASK_STOP_TOOL_NAME] {
        assert!(
            runtime
                .lookup(&ToolName::new(name).unwrap(), &access)
                .unwrap()
                .is_none(),
            "{name} must be withdrawn with the plugin"
        );
    }
}

#[tokio::test]
async fn reading_a_terminal_task_acknowledges_its_notification() {
    let dir = tempfile::tempdir().unwrap();
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let jobs = collecting_registry(dir.path(), Arc::clone(&events));
    let id = jobs
        .start(
            spec("session-1", Termination::Unsupported),
            Box::new(|_| Ok(())),
        )
        .unwrap();
    jobs.finish(&id, Terminal::Completed, Some("done".to_owned()));
    let mounted = mount(jobs.clone()).await.unwrap();
    let output = mounted
        .call(
            TASK_OUTPUT_TOOL_NAME,
            json!({"task_id": id.as_str(), "block": false}),
            "session-1",
        )
        .await;
    assert_eq!(output["status"], "completed");
    assert!(
        jobs.acknowledge(&id) == false,
        "TaskOutput already acknowledged the result"
    );
    mounted.retire().await;
}

#[tokio::test]
async fn stopping_a_running_task_acknowledges_before_the_stop_settles() {
    let dir = tempfile::tempdir().unwrap();
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let jobs = collecting_registry(dir.path(), Arc::clone(&events));
    let id = jobs
        .start(
            spec("session-1", Termination::Unsupported),
            Box::new(|_| Ok(())),
        )
        .unwrap();
    let mounted = mount(jobs.clone()).await.unwrap();
    let stop = mounted
        .call(
            TASK_STOP_TOOL_NAME,
            json!({"task_id": id.as_str()}),
            "session-1",
        )
        .await;
    assert_eq!(stop["status"], "unsupported");
    assert!(
        jobs.acknowledge(&id) == false,
        "TaskStop must acknowledge before requesting the stop"
    );
    mounted.retire().await;
}
