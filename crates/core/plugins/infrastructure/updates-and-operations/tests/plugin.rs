use codeagent_plugin_session_management::{
    storage::{SqliteStoragePlugin, SqliteStore},
    turn_storage::SnapshotCapturePlugin,
};
use codeagent_plugin_updates_and_operations::{ControlPlugin, Factory};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_services::{
    MaintenanceConfig, MaintenanceControl, MaintenanceDrain, MaintenanceEnvironment,
    MaintenanceFailure, MaintenanceStatus,
};
use futures_util::future::BoxFuture;
use std::sync::Arc;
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
    let control = ctx.lookup_service::<MaintenanceControl>().unwrap();
    assert!(control.is_active());
    drop(control.admit().unwrap());
    let foreign = agent_runtime_activity::DetachedWrites::default();
    let command = core_services::MaintenanceCommand {
        request_id: "foreign".into(),
        idempotency_key: "foreign".into(),
        expected_revision: 0,
        confirmation_token: None,
    };
    assert!(matches!(
        control
            .apply(
                foreign.admit().unwrap(),
                core_contracts::maintenance::OperatorMaintenanceAction::Enter,
                command,
                "invalid".into()
            )
            .await,
        Err(MaintenanceFailure::Unavailable)
    ));
    activation.deactivate().await.unwrap();
    assert!(!control.is_active());
    assert!(control.admit().is_err());
    assert!(ctx.lookup_service::<MaintenanceControl>().is_err());
    snapshots.dispose().await.unwrap();
    database.dispose().await.unwrap();
}
