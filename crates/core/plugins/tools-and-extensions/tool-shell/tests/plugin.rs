//! ShellExecutorPlugin publishes the Shell service over the Subprocess port.

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use cordis_plugin_sdk::Service;
use tool_execution_contracts::*;

use fixture::*;

#[tokio::test]
async fn shell_executor_plugin_publishes_service_and_rejects_calls_after_retire() {
    let f = Fixture::new().await;
    let service = f
        .context
        .get::<ShellExecutorService>()
        .expect("shell service must be published");
    assert_eq!(ShellExecutorService::NAME, "codeagent.shell.executor");
    let _ = service;
    assert!(
        f.shell_owner
            .dispose()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    let invocation = invoke(
        &f,
        call("Bash", serde_json::json!({"command": "printf leaked"})),
    )
    .await;
    assert!(invocation.outcome().is_err());
    let _ = f.tool_owner.dispose().await;
    let _ = f.subprocess_owner.dispose().await;
    let _ = f.runtime_owner.dispose().await;
}
