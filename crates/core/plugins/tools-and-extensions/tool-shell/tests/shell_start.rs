//! A started shell process outlives the call that started it.
//!
//! `execute` owns the process until it exits. `start` hands the live process to
//! the caller instead: no drop-cancellation, no foreground deadline, and output
//! can be redirected to a file so an unbounded producer never grows memory.
#[path = "support/shell_environment.rs"]
mod shell_environment;

use codeagent_plugin_local_subprocess_executor::{LocalSubprocessHost, LocalSubprocessHostConfig};
use codeagent_plugin_tool_shell::{LocalShellExecutor, ShellExecutorConfig};
use core_contracts::CancellationToken;
use shell_contracts::{ShellExecutor, ShellKind, ShellRequest};
use std::{collections::BTreeMap, num::NonZeroUsize, time::Duration};
use subprocess_contracts::SubprocessExecutorService;

/// Keeps the subprocess host alive for as long as the executor is used: the
/// executor holds the host weakly and reports `Unavailable` once it is dropped.
struct Started {
    shell: LocalShellExecutor,
    _host: LocalSubprocessHost,
    _directory: shell_environment::ShellTestDirectory,
}

fn executor(kind: ShellKind) -> Started {
    let directory = shell_environment::ShellTestDirectory::create();
    let host = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: NonZeroUsize::new(8).unwrap(),
        retirement_observation_timeout: Duration::from_secs(5),
        post_kill_confirmation_timeout: Duration::from_secs(3),
    })
    .unwrap();
    let program = shell_environment::programs()
        .into_iter()
        .find(|(found, _)| *found == kind)
        .map(|(_, program)| program);
    let shell = LocalShellExecutor::new(
        SubprocessExecutorService::new(host.executor()),
        ShellExecutorConfig {
            bash: program.clone(),
            powershell: program,
            termination_grace: Duration::from_millis(100),
        },
    )
    .unwrap();
    Started {
        shell,
        _host: host,
        _directory: directory,
    }
}

fn request(kind: ShellKind, script: &str, cwd: &std::path::Path) -> ShellRequest {
    ShellRequest {
        kind,
        script: script.into(),
        origin: Default::default(),
        cwd: cwd.to_owned(),
        env: BTreeMap::new(),
        timeout: Some(Duration::from_millis(1)),
        output_limit_bytes: 4096,
        output_file: None,
        on_output: None,
        cancellation: CancellationToken::new(),
    }
}

#[tokio::test]
async fn started_process_ignores_the_foreground_timeout_and_outlives_its_caller() {
    let started = executor(ShellKind::Bash);
    let shell = &started.shell;
    let directory = started._directory.path();
    let marker = directory.join("done");
    let script = format!(
        "sleep 1; printf finished > '{}'",
        marker.display().to_string().replace('\\', "/")
    );
    let process = shell
        .start(request(ShellKind::Bash, &script, directory))
        .await
        .expect("bash starts");
    // The 1ms timeout above would have killed a foreground `execute` long
    // before this sleep finished; a started process has no such deadline.
    tokio::time::timeout(Duration::from_secs(20), process.wait())
        .await
        .expect("started process is not bound by the request timeout")
        .expect("started process exits cleanly");
    assert!(
        marker.exists(),
        "the process ran to completion after start returned"
    );
}

#[tokio::test]
async fn started_process_without_a_file_keeps_bounded_capture() {
    let started = executor(ShellKind::Bash);
    let directory = started._directory.path();
    let process = started
        .shell
        .start(request(
            ShellKind::Bash,
            "printf captured-output",
            directory,
        ))
        .await
        .expect("bash starts");
    let outcome = process.wait().await.expect("started process exits cleanly");
    assert_eq!(outcome.exit_code, Some(0));
    assert_eq!(outcome.stdout, "captured-output");
}
#[tokio::test]
async fn started_process_streams_its_output_to_the_requested_file() {
    let started = executor(ShellKind::Bash);
    let shell = &started.shell;
    let directory = started._directory.path();
    let output = directory.join("output.log");
    let mut spec = request(ShellKind::Bash, "printf started-output", directory);
    spec.output_file = Some(output.clone());
    let process = shell.start(spec).await.expect("bash starts");
    let outcome = process.wait().await.expect("started process exits cleanly");
    let written = std::fs::read_to_string(&output).expect("output file");
    assert_eq!(outcome.exit_code, Some(0));
    // File output bypasses the parent, so the in-memory projection is empty.
    assert!(outcome.stdout.is_empty());
    assert_eq!(written, "started-output");
}

#[tokio::test]
async fn started_process_is_terminated_on_request() {
    let started = executor(ShellKind::Bash);
    let shell = &started.shell;
    let directory = started._directory.path();
    let marker = directory.join("started");
    let script = format!(
        "printf ready > '{}'; while :; do sleep 1; done",
        marker.display().to_string().replace('\\', "/")
    );
    let process = shell
        .start(request(ShellKind::Bash, &script, directory))
        .await
        .expect("bash starts");
    tokio::time::timeout(Duration::from_secs(20), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("process reached its idle loop");
    process.terminate().await.expect("termination is confirmed");
    let outcome = tokio::time::timeout(Duration::from_secs(20), process.wait())
        .await
        .expect("wait settles after termination")
        .expect("wait reports the exit");
    assert_ne!(
        outcome.exit_code,
        Some(0),
        "a terminated process did not exit cleanly"
    );
}
