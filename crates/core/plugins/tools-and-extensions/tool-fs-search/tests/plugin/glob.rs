use crate::{runtime_support, support::*};
use codeagent_plugin_local_subprocess_executor::LocalSubprocessExecutorPlugin;
use serde_json::json;
use tool_execution_contracts::*;

#[tokio::test]
async fn glob_dependency_remount_retracts_the_old_registration_and_rebinds_the_real_port() {
    let mut f = Fixture::new().await;
    f.file("visible.txt", 1);
    let ready = f
        .runtime
        .ready(
            runtime_support::call("Glob", json!({"pattern":"*.txt"})),
            f.runtime.call_context(),
        )
        .await;
    f.subprocess.dispose().await.unwrap();
    assert_eq!(
        f.tool.ready().await.unwrap().state,
        cordis_plugin_sdk::FiberState::Pending
    );
    assert!(
        f.runtime
            .service
            .lookup(&runtime_support::name("Glob"), &f.runtime.policy())
            .unwrap()
            .is_none()
    );
    f.subprocess = f
        .runtime
        .context
        .plugin(LocalSubprocessExecutorPlugin, f.native.executor())
        .await
        .unwrap();
    assert_eq!(
        f.tool.ready().await.unwrap().state,
        cordis_plugin_sdk::FiberState::Active
    );
    let stale = f.runtime.service.invoke(ready).await.unwrap();
    assert!(matches!(
        stale.outcome(),
        Err(ToolRuntimeError::StaleRegistration { .. })
    ));
    assert_eq!(f.native.snapshot().released_total, 0);
    assert_eq!(
        paths(f.invoke(json!({"pattern":"*.txt"})).await.as_ref()),
        ["visible.txt"]
    );
    f.close().await;
}

#[tokio::test]
async fn glob_retirement_cancels_a_real_process_without_cancelling_the_external_caller() {
    let f = Fixture::fault("hold", |_| {}).await;
    let (waiting, caller) = f.begin();
    f.started().await;
    let report = f.tool.dispose().await.unwrap();
    assert!(report.cleanup_failures.is_empty());
    let outcome = waiting.await.unwrap();
    assert_eq!(outcome.outcome(), &Err(ToolRuntimeError::Unavailable));
    assert!(!caller.is_cancelled());
    assert_eq!(f.native.snapshot().occupied, 0);
    f.close().await;
}

#[tokio::test]
async fn dropped_waiter_keeps_the_native_owner_until_real_cancellation_release() {
    let f = Fixture::fault("hold", |_| {}).await;
    let (waiting, caller) = f.begin();
    f.started().await;
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    assert_eq!(f.native.snapshot().occupied, 1);
    caller.cancel();
    f.released().await;
    f.close().await;
}

#[tokio::test]
async fn actual_search_timeout_returns_only_after_native_resources_are_released() {
    let f = Fixture::fault("hold", |options| {
        options.timeout = std::time::Duration::from_secs(2)
    })
    .await;
    let (waiting, caller) = f.begin();
    f.started().await;
    let outcome = waiting.await.unwrap();
    assert_eq!(outcome.outcome(), &Err(ToolRuntimeError::Timeout));
    assert!(!caller.is_cancelled());
    assert_eq!(f.native.snapshot().occupied, 0);
    f.close().await;
}
