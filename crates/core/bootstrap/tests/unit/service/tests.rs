//! 可信启动配置通过 Cordis 选择业务观察出口。

#[path = "tests/workspace_settings.rs"]
mod workspace_settings;

use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use super::{LocalService, startup::TrustedStartupPlugins};
use crate::observability::storage_metrics::StorageTelemetryService;
use crate::observability::tool_metrics::ToolTelemetryService;
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    Budget, KernelTextGateway, TextOperation, TextToolCall, TextToolOutcome,
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_session_management::storage::StorageError;
use codeagent_plugin_session_management::storage::{SessionCreate, WriteTransactionOutcome};
use cordis_rs::Service;
use core_contracts::CallContext;
use core_contracts::PluginId;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[tokio::test]
async fn configured_write_telemetry_preserves_transactions_after_sink_failure_or_retirement() {
    let directory = tempfile::tempdir().unwrap();
    let samples = Arc::new(Mutex::new(Vec::new()));
    let panic_sink = Arc::new(AtomicBool::new(false));
    let capture = samples.clone();
    let panic_on_write = panic_sink.clone();
    let mut service = LocalService::open_configured(
        directory.path(),
        "127.0.0.1:0".parse().unwrap(),
        "launcher",
        &Profile::default(),
        TrustedStartupPlugins {
            write_telemetry: Some(Arc::new(move |elapsed, outcome| {
                assert!(
                    !panic_on_write.load(Ordering::Relaxed),
                    "fixture sink failed"
                );
                capture.lock().unwrap().push((elapsed, outcome));
            })),
            ..Default::default()
        },
        async |_: &mut LocalService| Ok(()),
        |_| Ok(()),
    )
    .await
    .unwrap();
    let store = service.state.storage.clone().unwrap();
    samples.lock().unwrap().clear();

    store.create_legacy_local_session("success").unwrap();
    let failure = store.create_local_session(SessionCreate {
        session_id: "failure",
        request_id: "private-request",
        idempotency_key: "private-key",
        workspace_id: "missing",
        title: "private-title",
        config_profile: "default",
    });
    assert!(matches!(failure, Err(StorageError::NotFound(_))));
    let expected = [WriteTransactionOutcome::Ok, WriteTransactionOutcome::Error];
    assert_eq!(
        samples
            .lock()
            .unwrap()
            .iter()
            .map(|(_, outcome)| *outcome)
            .collect::<Vec<_>>(),
        expected,
    );

    panic_sink.store(true, Ordering::Relaxed);
    store.create_legacy_local_session("sink-panic").unwrap();
    assert!(store.owns_session("local-user", "sink-panic").unwrap());
    panic_sink.store(false, Ordering::Relaxed);

    let retired = service
        .runtime
        .service::<StorageTelemetryService>()
        .unwrap();
    assert!(
        service
            .runtime
            .unmount(&PluginId::from(StorageTelemetryService::NAME))
            .await
            .unwrap()
    );
    store
        .create_legacy_local_session("after-retirement")
        .unwrap();
    assert!(
        store
            .owns_session("local-user", "after-retirement")
            .unwrap()
    );
    assert_eq!(samples.lock().unwrap().len(), expected.len());
    drop(retired);
    service.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn configured_tool_telemetry_receives_real_outcome_until_retirement() {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let root = directory.path().canonicalize().unwrap();
    #[cfg(windows)]
    let root = directory.path();
    let data = root.join("private-data");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let profile =
        Profile::from_yaml("fixture", "runtime:\n  artifact_tool_enabled: true\n").unwrap();
    let samples = Arc::new(Mutex::new(Vec::new()));
    let capture = samples.clone();
    let mut service = LocalService::open_configured(
        &data,
        "127.0.0.1:0".parse().unwrap(),
        "launcher",
        &profile,
        TrustedStartupPlugins {
            tool_telemetry: Some(Arc::new(move |_, outcome| {
                capture.lock().unwrap().push(outcome)
            })),
            ..Default::default()
        },
        async |_: &mut LocalService| Ok(()),
        |_| Ok(()),
    )
    .await
    .unwrap();
    let gateway = service.artifact_gateway.clone();
    let call = TextToolCall {
        call_id: "private-tool-call".into(),
        operation: TextOperation::SaveArtifact,
        text: "private-input".into(),
    };
    let context = CallContext::new(
        "private-request".into(),
        "private-trace".into(),
        Instant::now() + Duration::from_secs(2),
        "local-user".into(),
    );
    let result = gateway
        .invoke_for_turn(&call, None, context.clone(), 1, Budget::new(1, 1))
        .await;
    assert!(matches!(result, Ok(TextToolOutcome::Denied)));
    assert_eq!(*samples.lock().unwrap(), ["permission_denied"]);

    assert!(
        service
            .runtime
            .unmount(&PluginId::from(ToolTelemetryService::NAME))
            .await
            .unwrap()
    );
    let result = gateway
        .invoke_for_turn(&call, None, context, 1, Budget::new(1, 1))
        .await;
    assert!(matches!(result, Ok(TextToolOutcome::Denied)));
    assert_eq!(*samples.lock().unwrap(), ["permission_denied"]);
    service.runtime.shutdown().await.unwrap();
}
