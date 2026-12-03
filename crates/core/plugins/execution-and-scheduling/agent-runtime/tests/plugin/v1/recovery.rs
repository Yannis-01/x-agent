use codeagent_plugin_agent_runtime::v1::application::{AppPlugin, AppState};
use codeagent_plugin_agent_runtime::v1::recovery::{
    RecoveryEvidencePlugin, RecoveryEvidenceService, RecoveryPlugin, RecoveryService,
    RecoveryServiceError, StartupState,
};
use codeagent_plugin_session_management::storage::{SqliteStoragePlugin, SqliteStore};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{FiberState, PreparedPlugin, Runtime};
use core_contracts::SessionId;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn read_only_recovery_evidence_remains_available_when_application_recovery_retires() {
    let store = SqliteStore::open_in_memory().unwrap();
    store.create_legacy_local_session("s").unwrap();
    let direct = store.scan_recovery_evidence("v1").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let diagnostic = ctx
        .spawn(PreparedPlugin::prepare(RecoveryEvidencePlugin, "v1".into()).unwrap())
        .await
        .unwrap();
    assert_eq!(diagnostic.state().state, FiberState::Pending);
    let storage = ctx
        .spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store).unwrap())
        .await
        .unwrap();
    let app = ctx
        .spawn(PreparedPlugin::prepare(AppPlugin::new(), Arc::default()).unwrap())
        .await
        .unwrap();
    let recovery = ctx
        .spawn(PreparedPlugin::prepare(RecoveryPlugin::new(), "v1".into()).unwrap())
        .await
        .unwrap();
    assert_eq!(recovery.ready().await.unwrap().state, FiberState::Active);
    assert_eq!(diagnostic.ready().await.unwrap().state, FiberState::Active);
    let service = ctx
        .reflect()
        .get::<RecoveryEvidenceService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();

    app.dispose().await.unwrap();
    assert_eq!(recovery.ready().await.unwrap().state, FiberState::Pending);
    assert_eq!(diagnostic.ready().await.unwrap().state, FiberState::Active);
    let evidence = service.scan().unwrap();
    let summary = service.scan_summary().unwrap();
    assert_eq!(summary.state, evidence.report.state);
    assert_eq!(summary.sessions_checked, evidence.report.sessions_checked);
    assert_eq!(evidence.report.state, direct.report.state);
    assert_eq!(
        evidence.report.last_sequence_by_session,
        direct.report.last_sequence_by_session
    );
    assert_eq!(evidence.report.issues, direct.report.issues);
    assert_eq!(evidence.unknown_side_effects, direct.unknown_side_effects);

    storage.dispose().await.unwrap();
    assert_eq!(diagnostic.ready().await.unwrap().state, FiberState::Pending);
    assert!(matches!(
        service.scan(),
        Err(RecoveryServiceError::Unavailable)
    ));
    diagnostic.dispose().await.unwrap();
    recovery.dispose().await.unwrap();
}

#[tokio::test]
async fn waits_for_dependencies_and_restores_the_published_application_state() {
    let state = Arc::new(Mutex::new(AppState::default()));
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-24T00:00:00Z";
    store
        .create_workspace("w", "u", "/workspace", "p", now)
        .unwrap();
    store
        .create_session("s", "w", "c", "2027-02-20T00:00:00Z", now)
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = PreparedPlugin::prepare(RecoveryPlugin::new(), "v1".into()).unwrap();
    let recovery = ctx.spawn(plugin).await.unwrap();
    assert_eq!(recovery.state().state, FiberState::Pending);

    let storage = ctx
        .spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store).unwrap())
        .await
        .unwrap();
    let app = ctx
        .spawn(PreparedPlugin::prepare(AppPlugin::new(), state.clone()).unwrap())
        .await
        .unwrap();
    assert_eq!(recovery.ready().await.unwrap().state, FiberState::Active);
    let service = ctx
        .reflect()
        .get::<RecoveryService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let report = service.synchronize_startup().unwrap();
    assert_eq!(report.sessions_checked, 1);
    let plan = service.scan().unwrap();
    assert_eq!(plan.state, StartupState::Ready);
    assert_eq!(service.last_plan().unwrap(), Some(plan.clone()));
    service.apply_plan(&plan).unwrap();
    assert!(
        state
            .lock()
            .unwrap()
            .session(&SessionId::from("s"))
            .is_some()
    );

    app.dispose().await.unwrap();
    assert_eq!(recovery.ready().await.unwrap().state, FiberState::Pending);
    assert!(matches!(
        service.scan(),
        Err(RecoveryServiceError::Unavailable)
    ));
    assert!(matches!(
        service.synchronize_startup(),
        Err(RecoveryServiceError::Unavailable),
    ));
    recovery.dispose().await.unwrap();
    storage.dispose().await.unwrap();
}
