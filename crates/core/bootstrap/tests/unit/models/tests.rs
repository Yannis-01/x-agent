use super::*;
use crate::mock_runtime::application::AppPlugin;
use crate::service::builtin_runtime::BuiltinRuntime;
use cordis_rs::{PreparedPlugin, Runtime};

#[tokio::test]
async fn retiring_managed_app_keeps_business_operations_closed() {
    let mut state = ServerState::default();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let other = Arc::new(Mutex::new(AppState::default()));
    let wrong = ctx
        .spawn(PreparedPlugin::prepare(AppPlugin::new(), other).unwrap())
        .await
        .unwrap();
    let service = ctx
        .get::<AppService>()
        .unwrap()
        .trace(ctx.clone())
        .original()
        .clone();
    assert!(state.bind_app(service).is_err());
    wrong.dispose().await.unwrap();

    let mounted = ctx
        .spawn(PreparedPlugin::prepare(AppPlugin::new(), state.app.clone()).unwrap())
        .await
        .unwrap();
    state
        .bind_app(
            ctx.get::<crate::mock_runtime::application::AppService>()
                .unwrap()
                .trace(ctx.clone())
                .original()
                .clone(),
        )
        .unwrap();
    assert_eq!(state.lock_app().unwrap().session_count(), 0);
    let held = state.lock_app().unwrap();
    assert!(matches!(state.try_lock_app(), Err(AppAccessError::Busy)));
    drop(held);

    mounted.dispose().await.unwrap();
    assert!(matches!(state.lock_app(), Err(AppAccessError::Unavailable)));
    assert!(matches!(
        state.try_lock_app(),
        Err(AppAccessError::Unavailable),
    ));
}

#[tokio::test]
async fn custom_models_is_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.model_catalog_reader().custom_models().is_none());
}

#[tokio::test]
async fn custom_models_is_resolved_through_the_lifecycle_context() {
    use codeagent_plugin_cac_llm::{CatalogConfig, CatalogPlugin, ProviderRegistration};
    use codeagent_plugin_model_custom::{CustomModelPlugin, CustomModelPluginConfig, CustomModels};
    use codeagent_plugin_model_providers::LoopbackModelProvider;
    use core_contracts::ModelRef;
    use model_access_contracts::services::LlmRuntime;

    let mut runtime = BuiltinRuntime::new();
    let provider = LoopbackModelProvider::new(
        ([127, 0, 0, 1], 8081).into(),
        "model",
        Some("fixture-secret"),
    )
    .unwrap();
    runtime
        .mount_service::<_, LlmRuntime>(
            CatalogPlugin::default(),
            CatalogConfig {
                default: ModelRef {
                    provider_id: Some("fixture".into()),
                    model_id: "model".into(),
                },
                providers: vec![ProviderRegistration {
                    id: "fixture".into(),
                    name: "Fixture".into(),
                    models: [("model".into(), provider)].into(),
                }],
            },
        )
        .await
        .unwrap();
    runtime
        .mount_service::<_, CustomModels>(
            CustomModelPlugin,
            CustomModelPluginConfig::from_registrations(Vec::new()),
        )
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.model_catalog_reader().custom_models().is_some());
}

#[tokio::test]
async fn turn_context_is_absent_without_service_or_storage() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.turn_context().is_none());
}

#[tokio::test]
async fn turn_context_keeps_the_standalone_storage_fallback() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_lifecycle_context(runtime.context());
    assert!(state.turn_context().is_some());
}

#[tokio::test]
async fn turn_context_resolves_the_registered_service() {
    use crate::turn_runner::TurnContextService;
    use codeagent_plugin_session_management::storage::SqliteStoragePlugin;
    use codeagent_plugin_session_management::turn_storage::TurnContextPlugin;

    let store = SqliteStore::open_in_memory().unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, SqliteStore>(SqliteStoragePlugin, store.clone())
        .await
        .unwrap();
    let storage = runtime.service::<SqliteStore>().unwrap();
    runtime
        .mount_service::<_, TurnContextService>(TurnContextPlugin, storage)
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.turn_context().is_some());
}

struct FixtureVerifiedReader;

impl core_contracts::VerifiedEventReader for FixtureVerifiedReader {
    fn event_head(
        &self,
        session: &str,
    ) -> Result<Option<i64>, core_contracts::VerifiedEventReadError> {
        Ok((session == "fixture").then_some(42))
    }

    fn event_position_exists(
        &self,
        _: &str,
        _: i64,
    ) -> Result<bool, core_contracts::VerifiedEventReadError> {
        Ok(false)
    }

    fn read_verified_events(
        &self,
        _: &str,
        _: i64,
        _: usize,
    ) -> Result<core_contracts::VerifiedEventPage, core_contracts::VerifiedEventReadError> {
        Ok(core_contracts::VerifiedEventPage::Page(Vec::new()))
    }
}

#[tokio::test]
async fn verified_event_reader_is_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.registered_event_reader().is_none());
}

#[tokio::test]
async fn verified_event_reader_resolves_the_registered_service() {
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, crate::events::EventReadService>(
            crate::events::EventReadPlugin,
            Arc::new(FixtureVerifiedReader),
        )
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    let reader = state.registered_event_reader().unwrap();
    assert_eq!(
        core_contracts::VerifiedEventReader::event_head(reader.as_ref(), "fixture").unwrap(),
        Some(42)
    );
}

#[tokio::test]
async fn notification_inbox_keeps_the_standalone_storage_fallback() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_lifecycle_context(runtime.context());
    assert!(state.notification_inbox().is_some());
}

#[tokio::test]
async fn notification_inbox_stays_unavailable_when_the_verified_reader_is_registered() {
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, crate::events::EventReadService>(
            crate::events::EventReadPlugin,
            Arc::new(FixtureVerifiedReader),
        )
        .await
        .unwrap();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_lifecycle_context(runtime.context());
    assert!(state.notification_inbox().is_none());
}

#[tokio::test]
async fn notification_inbox_resolves_the_registered_service() {
    use crate::notifications::{NotificationPlugin, NotificationService};
    use codeagent_plugin_session_management::storage::SqliteStoragePlugin;

    let store = SqliteStore::open_in_memory().unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, SqliteStore>(SqliteStoragePlugin, store.clone())
        .await
        .unwrap();
    let storage = runtime.service::<SqliteStore>().unwrap();
    runtime
        .mount_service::<_, NotificationService>(NotificationPlugin, storage)
        .await
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.bind_lifecycle_context(runtime.context());
    assert!(state.notification_inbox().is_some());
}

#[tokio::test]
async fn recovery_evidence_is_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.recovery_evidence().is_none());
}

#[tokio::test]
async fn recovery_evidence_resolves_the_registered_service() {
    use crate::mock_runtime::recovery::{RecoveryEvidencePlugin, RecoveryEvidenceService};
    use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
    use codeagent_plugin_session_management::storage::SqliteStoragePlugin;

    let store = SqliteStore::open_in_memory().unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, SqliteStore>(SqliteStoragePlugin, store)
        .await
        .unwrap();
    runtime
        .mount_service::<_, RecoveryEvidenceService>(
            RecoveryEvidencePlugin,
            SNAPSHOT_SCHEMA_VERSION.into(),
        )
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.recovery_evidence().is_some());
}

#[tokio::test]
async fn tool_telemetry_is_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.registered_tool_telemetry().is_none());
}

#[tokio::test]
async fn tool_telemetry_resolves_the_registered_service() {
    use crate::observability::tool_metrics::{
        ToolTelemetryPlugin, ToolTelemetryService, ToolTelemetrySink,
    };

    let samples = Arc::new(Mutex::new(Vec::new()));
    let capture = samples.clone();
    let sink: ToolTelemetrySink = Arc::new(move |_, outcome| {
        capture.lock().unwrap().push(outcome);
    });
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, ToolTelemetryService>(ToolTelemetryPlugin, Some(sink))
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    state
        .tool_telemetry_handle()
        .unwrap()
        .record(std::time::Duration::ZERO, "registered");
    assert_eq!(*samples.lock().unwrap(), ["registered"]);
}

#[tokio::test]
async fn managed_kernel_is_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.registered_kernel().is_none());
}

#[tokio::test]
async fn managed_kernel_resolves_the_registered_service() {
    let mut runtime = BuiltinRuntime::new();
    crate::service::critical_kernel::mount_fixture(&mut runtime).await;
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.registered_kernel().is_some());
}

#[tokio::test]
async fn turn_lifecycle_is_absent_without_service_or_storage() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.turn_lifecycle().is_none());
}

#[tokio::test]
async fn turn_lifecycle_keeps_the_standalone_storage_fallback() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_lifecycle_context(runtime.context());
    assert!(state.turn_lifecycle().is_some());
}

#[tokio::test]
async fn turn_lifecycle_resolves_the_registered_service() {
    use crate::persistence::{TurnLifecyclePlugin, TurnLifecycleService};
    use codeagent_plugin_session_management::storage::SqliteStoragePlugin;

    let store = SqliteStore::open_in_memory().unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, SqliteStore>(SqliteStoragePlugin, store.clone())
        .await
        .unwrap();
    let storage = runtime.service::<SqliteStore>().unwrap();
    runtime
        .mount_service::<_, TurnLifecycleService>(TurnLifecyclePlugin, storage)
        .await
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.bind_lifecycle_context(runtime.context());
    assert!(state.turn_lifecycle().is_some());
}

#[tokio::test]
async fn task_jobs_is_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.task_jobs().is_none());
}

#[tokio::test]
async fn task_jobs_resolves_the_registered_service() {
    use codeagent_plugin_task_jobs::plugin::jobs::{
        TaskJobsPlugin, TaskJobsPluginConfig, TaskJobsService,
    };
    use task_jobs_contracts::JobEvent;

    let directory = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, TaskJobsService>(
            TaskJobsPlugin,
            TaskJobsPluginConfig {
                activity: Default::default(),
                enabled: true,
                max_running_per_session: 10,
                output_limit: 1024,
                termination_grace: std::time::Duration::from_secs(1),
                output_root: directory.path().join("tasks"),
                events: Arc::new(|_: JobEvent| {}),
            },
        )
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.task_jobs().is_some());
}

#[tokio::test]
async fn effect_ledger_is_absent_without_service_or_storage() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.effect_ledger().is_none());
}

#[tokio::test]
async fn effect_ledger_keeps_the_standalone_storage_fallback() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_lifecycle_context(runtime.context());
    assert!(state.effect_ledger().is_some());
}

#[tokio::test]
async fn effect_ledger_stays_unavailable_when_policy_is_retired() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_lifecycle_context(runtime.context());
    state.disable_policy();
    assert!(state.effect_ledger().is_none());
}

#[tokio::test]
async fn effect_ledger_resolves_the_registered_service() {
    use crate::side_effects::EffectLedgerService;
    use codeagent_plugin_session_management::storage::SqliteStoragePlugin;
    use codeagent_plugin_session_management::turn_storage::EffectLedgerPlugin;

    let store = SqliteStore::open_in_memory().unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, SqliteStore>(SqliteStoragePlugin, store.clone())
        .await
        .unwrap();
    let storage = runtime.service::<SqliteStore>().unwrap();
    runtime
        .mount_service::<_, EffectLedgerService>(EffectLedgerPlugin, storage)
        .await
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.bind_lifecycle_context(runtime.context());
    assert!(state.effect_ledger().is_some());
}

#[tokio::test]
async fn event_scopes_are_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.event_scopes().is_none());
}

#[tokio::test]
async fn event_scopes_resolve_the_registered_service() {
    use crate::service::event_scopes::EventScopesPlugin;
    use core_runtime_services::event_scopes::EventScopesService;

    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, EventScopesService>(EventScopesPlugin, ())
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.event_scopes().is_some());
}

#[tokio::test]
async fn sse_event_bus_is_absent_without_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.sse_event_bus().is_none());
}

#[tokio::test]
async fn sse_event_bus_resolves_the_registered_service() {
    use crate::service::event_scopes::EventScopesPlugin;
    use core_runtime_services::event_scopes::EventScopesService;

    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, EventScopesService>(EventScopesPlugin, ())
        .await
        .unwrap();
    crate::mount_sse_event_bus(&mut runtime).await.unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.sse_event_bus().is_some());
}
