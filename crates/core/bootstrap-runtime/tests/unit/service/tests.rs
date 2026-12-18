//! 可信启动配置通过 Cordis 选择业务观察出口。

#[path = "tests/current_values.rs"]
mod current_values;
#[path = "launch_context.rs"]
mod launch_context;
#[path = "tests/workspace_settings.rs"]
mod workspace_settings;

use super::{LocalService, startup::TrustedStartupPlugins};
use crate::ServerState;
use crate::mock_runtime::agent_loop::{
    Budget, KernelTextGateway, TextOperation, TextToolCall, TextToolOutcome,
};
use crate::observability::storage_metrics::StorageTelemetryService;
use crate::observability::tool_metrics::ToolTelemetryService;
use crate::service::builtin_runtime::BuiltinRuntime;
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
use codeagent_plugin_model_providers::{
    LoopbackModelPlugin, LoopbackModelProvider, LoopbackModelService,
};
use codeagent_plugin_session_management::storage::WriteTransactionOutcome;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use cordis_rs::Service;
use core_contracts::CallContext;
use core_contracts::PluginId;
use fs_contracts::services::FileSystemService;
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
    // 同一会话重复登记失败，写入事务以错误结束。
    let failure = store.create_legacy_local_session("success");
    assert!(failure.is_err());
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
#[ignore = "v1 持久 Turn 已删除；mock 不执行 Turn，原用例等待 V2 宿主接入"]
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
    let gateway = service.artifact_gateway();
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

#[tokio::test]
async fn native_loader_is_installed_before_core_builtins_and_shuts_down_with_the_host() {
    use cordis_loader::PluginLoader;
    use cordis_rs::loader::TreeLoader;
    let directory = tempfile::tempdir().unwrap();
    let mut service =
        LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
            .await
            .unwrap();
    let loader = service.native_plugin_loader().unwrap();
    let tree = loader.configuration().unwrap();
    let context = service.runtime.context();
    assert!(directory.path().join("native-plugins").is_dir());
    assert!(
        tree.store(crate::service::PersistenceService::NAME)
            .is_some()
    );
    assert!(
        tree.live()
            .get(crate::service::PersistenceService::NAME)
            .is_some()
    );
    assert_eq!(loader.entries().len(), tree.live().entries().len());
    assert!(!loader.entries().is_empty());
    service.runtime.shutdown().await.unwrap();
    assert!(context.get::<PluginLoader>().is_err());
    assert!(context.get::<TreeLoader>().is_err());
    assert!(context.get::<crate::service::PersistenceService>().is_err());
}

#[tokio::test]
async fn file_system_handle_is_absent_without_the_mounted_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(super::resolve_file_system(&state).is_none());
}

#[tokio::test]
async fn file_system_handle_resolves_through_the_lifecycle_context() {
    let directory = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, FileSystemService>(
            FileSystemPlugin,
            FileSystemConfig::new(directory.path()),
        )
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(super::resolve_file_system(&state).is_some());
}

#[tokio::test]
async fn storage_handle_is_absent_without_the_mounted_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(super::resolve_storage_service(&state).is_none());
}

#[tokio::test]
async fn storage_handle_resolves_through_the_lifecycle_context() {
    use codeagent_plugin_storage::{StorageConfig, StoragePlugin};
    use storage_contracts::services::StorageService;

    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, StorageService>(StoragePlugin, StorageConfig::default())
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(super::resolve_storage_service(&state).is_some());
}

struct TestArtifactGatewayPlugin;

impl Plugin for TestArtifactGatewayPlugin {
    type Config = crate::ArtifactGateway;
    type Input = crate::ArtifactGateway;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.artifact-gateway"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        gateway: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(gateway.clone()))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn manual_model_probe_is_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(super::resolve_manual_model_probe(&state).is_none());
}

#[tokio::test]
async fn manual_model_probe_resolves_the_registered_service() {
    let provider =
        LoopbackModelProvider::new("127.0.0.1:1".parse().unwrap(), "fixture", None).unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, LoopbackModelService>(LoopbackModelPlugin, provider)
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(super::resolve_manual_model_probe(&state).is_some());
}

#[tokio::test]
async fn artifact_gateway_is_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(super::resolve_artifact_gateway(&state).is_none());
}

#[tokio::test]
async fn artifact_gateway_resolves_the_registered_service() {
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, crate::ArtifactGateway>(
            TestArtifactGatewayPlugin,
            crate::ArtifactGateway::default(),
        )
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(super::resolve_artifact_gateway(&state).is_some());
}
