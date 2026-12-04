//! Caller cancellation reaches the real process tree and releases its slot.
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use std::time::Duration;

use codeagent_plugin_tool_shell::{BASH_TOOL_NAME, POWERSHELL_TOOL_NAME};
use core_contracts::CancellationToken;
use shell_contracts::*;
use tool_execution_contracts::*;

use fixture::*;

/// The interpreter writes a marker after it has started and then idles, so the
/// test cancels a live process instead of racing a finished one.
fn waiting_script(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Bash => "printf ready > started; while :; do sleep 1; done",
        ShellKind::PowerShell => {
            "[IO.File]::WriteAllText((Join-Path (Get-Location).Path 'started'),'ready'); while ($true) { Start-Sleep -Seconds 1 }"
        }
    }
}

fn tool_name(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Bash => BASH_TOOL_NAME,
        ShellKind::PowerShell => POWERSHELL_TOOL_NAME,
    }
}

async fn wait_for_start(f: &Fixture) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !f.root.path().join("started").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("real shell started marker");
}

#[tokio::test]
async fn caller_cancellation_terminates_the_process_and_returns_cancelled() {
    for (kind, _) in shell_environment::programs() {
        let f = Fixture::configured(kind, |_, _| {}, Some(PreToolDecision::Allow)).await;
        let token = CancellationToken::new();
        let context = call_context_with_token(&f, token.clone());
        let name = tool_name(kind);
        let started = std::time::Instant::now();
        let service = f.service.clone();
        let prepare = service
            .prepare(
                call(name, serde_json::json!({ "command": waiting_script(kind) })),
                context,
            )
            .await
            .unwrap();
        let prepared = match prepare {
            ToolPreparation::Ready(prepared) => prepared,
            ToolPreparation::Finished(result) => panic!("unexpected finish: {result:?}"),
        };
        let execution = tokio::spawn(async move { service.invoke(prepared).await.unwrap() });
        wait_for_start(&f).await;
        token.cancel();
        let invocation = tokio::time::timeout(Duration::from_secs(15), execution)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(invocation.outcome(), Err(ToolRuntimeError::Cancelled)),
            "{kind:?}: {:?}",
            invocation.outcome()
        );
        assert!(
            started.elapsed() < Duration::from_secs(12),
            "cancellation must not wait for the natural end"
        );
        assert_eq!(f.native.snapshot().occupied, 0);
        close(f).await;
    }
}

#[tokio::test]
async fn dropping_the_caller_wait_cancels_and_releases_the_native_owner() {
    for (kind, _) in shell_environment::programs() {
        let f = Fixture::configured(kind, |_, _| {}, Some(PreToolDecision::Allow)).await;
        let service = f.service.clone();
        let prepare = service
            .prepare(
                call(
                    tool_name(kind),
                    serde_json::json!({ "command": waiting_script(kind) }),
                ),
                call_context(&f),
            )
            .await
            .unwrap();
        let prepared = match prepare {
            ToolPreparation::Ready(prepared) => prepared,
            ToolPreparation::Finished(result) => panic!("unexpected finish: {result:?}"),
        };
        let execution = tokio::spawn(async move { service.invoke(prepared).await.unwrap() });
        wait_for_start(&f).await;
        execution.abort();
        assert!(execution.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(15), async {
            while f.native.snapshot().occupied != 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("subprocess host must release the aborted range");
        close(f).await;
    }
}
