use codeagent_plugin_session_management::{
    storage::{SqliteStoragePlugin, SqliteStore},
    turn_storage::SnapshotCapturePlugin,
};
use codeagent_plugin_updates_and_operations::{
    ControlPlugin, Factory, ReleaseQueryConfig, ReleaseQueryPlugin,
};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_runtime_services::{
    maintenance::MaintenanceConfig, maintenance::MaintenanceControl, maintenance::MaintenanceDrain,
    maintenance::MaintenanceEnvironment, maintenance::MaintenanceFailure,
    maintenance::MaintenanceStatus,
};
use futures_util::{StreamExt, future::BoxFuture};
use std::sync::Arc;
use tokio::sync::watch;
use updates_and_operations_contracts::service::{UpdateFacade, UpdateFacadeService};
use updates_and_operations_contracts::updates::{DownloadInput, TransferEvent, UpdateError};
struct Environment;
impl MaintenanceEnvironment for Environment {
    fn begin_drain(&self) -> Result<Option<MaintenanceDrain>, MaintenanceFailure> {
        Ok(None)
    }
    fn resume_dispatch(&self) -> BoxFuture<'_, Result<(), MaintenanceFailure>> {
        Box::pin(async { Ok(()) })
    }
    fn settle_startup(&self) -> BoxFuture<'_, Result<(), MaintenanceFailure>> {
        Box::pin(async { Ok(()) })
    }
    fn check_exit(&self) -> BoxFuture<'_, Result<(), MaintenanceFailure>> {
        Box::pin(async { Ok(()) })
    }
    fn publish_status(&self, _: MaintenanceStatus) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}
#[tokio::test]
async fn maintenance_control_uses_real_ports_and_closes_old_write_admission_on_retirement() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let store = SqliteStore::open_in_memory().unwrap();
    let database = ctx
        .spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store.clone()).unwrap())
        .await
        .unwrap();
    let snapshots = ctx
        .spawn(PreparedPlugin::prepare(SnapshotCapturePlugin, Arc::new(store)).unwrap())
        .await
        .unwrap();
    let config = MaintenanceConfig {
        business: Default::default(),
        background: Default::default(),
        environment: Arc::new(Environment),
        snapshot_schema: "codeagent.snapshot.v1".into(),
    };
    let activation = Factory.activate(&ctx, ControlPlugin, config).await.unwrap();
    // Retain a value snapshot to test the backend after Cordis withdrawal.
    let control = ctx
        .get::<MaintenanceControl>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    assert!(control.is_active());
    drop(control.admit().unwrap());
    let foreign = agent_runtime_activity::DetachedWrites::default();
    let command = core_runtime_services::maintenance::MaintenanceCommand {
        request_id: "foreign".into(),
        idempotency_key: "foreign".into(),
        expected_revision: 0,
        confirmation_token: None,
    };
    assert!(matches!(
        control
            .apply(
                foreign.admit().unwrap(),
                agent_runtime_contracts::maintenance::OperatorMaintenanceAction::Enter,
                command,
                "invalid".into()
            )
            .await,
        Err(MaintenanceFailure::Unavailable)
    ));
    activation.deactivate().await.unwrap();
    assert!(!control.is_active());
    assert!(control.admit().is_err());
    assert!(ctx.get::<MaintenanceControl>().is_err());
    snapshots.dispose().await.unwrap();
    database.dispose().await.unwrap();
}

#[tokio::test]
async fn update_facade_retires_with_its_provider_generation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (shutdown, _stopping) = watch::channel(false);
    let config = ReleaseQueryConfig {
        version: "1.0.0".into(),
        commit_id: None,
        build_time: None,
        package_type: "test".into(),
        client_type: "cli3.x".into(),
        disable_update: true,
        force_endpoint: None,
        latest_endpoint: None,
        access_endpoint: None,
        online: None,
    };
    let activation = Factory
        .activate(&ctx, ReleaseQueryPlugin::new(shutdown), config)
        .await
        .unwrap();
    let facade = ctx
        .reflect()
        .get::<UpdateFacadeService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(facade.check_update().await.unwrap().offer.is_none());
    assert!(facade.check_version_access().await.unwrap().accessible);

    activation.deactivate().await.unwrap();
    assert!(ctx.get::<UpdateFacadeService>().is_err());
    assert_eq!(facade.check_update().await, Err(UpdateError::Retired));
    let mut frames = facade.download_update(DownloadInput {
        url: "https://releases.example/native.zip".into(),
        sha256: None,
        dest_path: None,
    });
    assert!(matches!(
        frames.next().await,
        Some(TransferEvent::Complete(Err(UpdateError::Retired)))
    ));
    assert!(frames.next().await.is_none());
}
