//! `run_in_background` hands the process to the task registry instead of the caller.

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use codeagent_plugin_task_jobs::plugin::jobs::TaskJobsRegistry;
use core_contracts::SessionId;
use fixture::*;
use shell_contracts::ShellKind;
use std::sync::{Arc, Mutex};
use task_jobs_contracts::{JobEvent, JobStatus, TaskJobs};
use tool_execution_contracts::*;

fn registry(root: &std::path::Path) -> (Arc<TaskJobsRegistry>, Arc<Mutex<Vec<JobEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let registry = TaskJobsRegistry::new(
        task_jobs_contracts::TaskJobsConfig {
            enabled: true,
            max_running_per_session: 4,
            output_limit: 64 * 1024,
            termination_grace: std::time::Duration::from_millis(200),
            output_root: root.join("task-outputs"),
        },
        Arc::new(move |event| sink.lock().unwrap().push(event)),
    );
    (Arc::new(registry), events)
}

fn bash(command: &str, background: bool) -> ToolCall {
    call(
        "Bash",
        serde_json::json!({"command": command, "run_in_background": background}),
    )
}

fn completed(invocation: &ToolInvocationResult) -> &ToolResult {
    match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => result,
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn a_call_without_background_permission_rejects_run_in_background() {
    let jobs_dir = shell_environment::ShellTestDirectory::create();
    let (jobs, _events) = registry(jobs_dir.path());
    let f = Fixture::with_jobs(ShellKind::Bash, jobs.clone()).await;
    let invocation = invoke_without_background(&f, bash("printf x", true)).await;
    // The permission is a per-call fact the caller supplies at execution time,
    // so the tool body reports it. The runtime hands that back to the model as
    // an error result it can act on in the same turn.
    let output = completed(&invocation);
    assert!(output.is_error);
    assert!(
        output
            .content
            .contains("run_in_background is unavailable for this call"),
        "{}",
        output.content
    );
    assert!(jobs.list(&SessionId::from("session".to_owned())).is_empty());
    close(f).await;
}

#[tokio::test]
async fn background_bash_returns_a_task_id_and_the_process_runs_detached() {
    let jobs_dir = shell_environment::ShellTestDirectory::create();
    let (jobs, events) = registry(jobs_dir.path());
    let f = Fixture::with_jobs(ShellKind::Bash, jobs.clone()).await;
    let marker = f.root.path().join("done");
    let script = format!(
        "sleep 0.3; printf finished > '{}'",
        marker.display().to_string().replace('\\', "/")
    );
    let invocation = invoke(&f, bash(&script, true)).await;
    let output = completed(&invocation);
    assert!(!output.is_error);
    let structured = output.structured.as_ref().expect("structured output");
    assert_eq!(structured["status"], "background");
    let task_id = structured["task_id"].as_str().expect("task id");
    assert!(task_id.contains('_'), "task id carries a type prefix");
    assert!(output.content.contains(task_id));
    // 模型拿到的输出文件路径必须与注册表记录一致，才能用 Read 直接读。
    let reported = structured["output_file"].as_str().expect("output file");
    assert!(output.content.contains(reported));
    let view = jobs
        .get(&task_jobs_contracts::JobId::new(task_id))
        .expect("record");
    assert_eq!(
        view.output_file.as_deref(),
        Some(std::path::Path::new(reported))
    );
    // The tool returned before the command finished; the registry owns the wait.
    assert!(!marker.exists());
    let listed = jobs.list(&SessionId::from("session".to_owned()));
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].status, JobStatus::Running);
    assert_eq!(listed[0].label, script);
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if jobs
                .get(&task_jobs_contracts::JobId::new(task_id))
                .is_some_and(|view| view.status.is_terminal())
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the registry settles the background process");
    assert!(marker.exists(), "the detached process ran to completion");
    let view = jobs
        .get(&task_jobs_contracts::JobId::new(task_id))
        .expect("the settled record stays readable");
    assert_eq!(view.status, JobStatus::Completed);
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.task_id.as_str() == task_id),
        "the registry published a task event for the started job"
    );
    close(f).await;
}

#[tokio::test]
async fn background_bash_streams_output_into_the_registry_file() {
    let jobs_dir = shell_environment::ShellTestDirectory::create();
    let (jobs, _events) = registry(jobs_dir.path());
    let f = Fixture::with_jobs(ShellKind::Bash, jobs.clone()).await;
    let invocation = invoke(&f, bash("printf background-output", true)).await;
    let structured = completed(&invocation)
        .structured
        .clone()
        .expect("structured");
    let task_id = task_jobs_contracts::JobId::new(structured["task_id"].as_str().unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while jobs
            .get(&task_id)
            .is_some_and(|view| !view.status.is_terminal())
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the process settles");
    let view = jobs.get(&task_id).expect("record");
    let output_file = view.output_file.expect("redirect mode has an output file");
    let written = std::fs::read_to_string(&output_file).expect("output file");
    assert_eq!(written, "background-output");
    close(f).await;
}

#[tokio::test]
async fn background_bash_is_rejected_without_a_registry() {
    let f = Fixture::new().await;
    let invocation = invoke(&f, bash("printf x", true)).await;
    assert!(matches!(
        invocation.outcome(),
        Err(ToolRuntimeError::InvalidInput { .. })
    ));
    close(f).await;
}

#[tokio::test]
async fn powershell_rejects_run_in_background_before_policy() {
    let f = Fixture::configured(
        ShellKind::PowerShell,
        |_, _| {},
        Some(PreToolDecision::Allow),
    )
    .await;
    let invocation = invoke(
        &f,
        call(
            "PowerShell",
            serde_json::json!({"command": "Write-Output x", "run_in_background": true}),
        ),
    )
    .await;
    assert!(matches!(
        invocation.outcome(),
        Err(ToolRuntimeError::InvalidInput { .. })
    ));
    assert!(f.seen.lock().unwrap().is_empty(), "rejected before policy");
    close(f).await;
}
