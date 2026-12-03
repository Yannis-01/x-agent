//! SQLite 服务经过真实运行时挂载后的读写与撤回。

use codeagent_plugin_session_management::storage::{SqliteStoragePlugin, SqliteStore};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use tokio::runtime::Handle;

#[tokio::test]
async fn storage_plugin_publishes_the_prepared_store_and_withdraws_it_on_dispose() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    assert!(context.get::<SqliteStore>().is_err());

    let store = SqliteStore::open_in_memory().unwrap();
    let original = store.clone();
    let fiber = context
        .spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store).unwrap())
        .await
        .unwrap();

    let service = context
        .reflect()
        .get::<SqliteStore>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let now = "2026-11-24T00:00:00Z";
    service.create_workspace("w", "u", "w", "p", now).unwrap();
    original
        .create_session("s", "w", "c", "2027-02-22T00:00:00Z", now)
        .unwrap();

    fiber.dispose().await.unwrap();
    assert!(context.get::<SqliteStore>().is_err());
}

#[tokio::test]
async fn cached_storage_ports_reject_new_work_after_retirement() {
    use agent_runtime_contracts::maintenance::*;
    use core_runtime_services::maintenance::MaintenanceStoreService;
    use identity_and_credentials_contracts::DeviceCredentialStore;
    use identity_and_credentials_contracts::services::DeviceCredentialStoreService;
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let store = SqliteStore::open_in_memory().unwrap();
    let original = store.clone();
    let fiber = context
        .spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store).unwrap())
        .await
        .unwrap();
    let maintenance = context
        .reflect()
        .get::<MaintenanceStoreService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let credentials = context
        .reflect()
        .get::<DeviceCredentialStoreService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(
        maintenance.operator_maintenance_state().unwrap().phase,
        OperatorMaintenancePhase::Ready
    );
    fiber.dispose().await.unwrap();
    assert!(matches!(
        maintenance.begin_operator_maintenance(OperatorMaintenanceCommand {
            request_id: "after-retire",
            idempotency_key: "after-retire",
            expected_revision: 0,
            action: OperatorMaintenanceAction::Enter,
            token_digest: "digest",
        }),
        Err(MaintenanceStoreError::Unavailable(_))
    ));
    assert!(
        credentials
            .register_device_identity("device", "owner", "key", 1)
            .is_err()
    );
    assert_eq!(
        original.operator_maintenance_state().unwrap().phase,
        OperatorMaintenancePhase::Ready
    );
}

#[tokio::test]
async fn maintenance_port_preserves_idempotency_conflicts() {
    use agent_runtime_contracts::maintenance::*;
    use core_runtime_services::maintenance::MaintenanceStoreService;
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(
            PreparedPlugin::prepare(SqliteStoragePlugin, SqliteStore::open_in_memory().unwrap())
                .unwrap(),
        )
        .await
        .unwrap();
    let maintenance = ctx
        .reflect()
        .get::<MaintenanceStoreService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let digest = "0".repeat(64);
    let command = OperatorMaintenanceCommand {
        request_id: "first",
        idempotency_key: "same-key",
        expected_revision: 0,
        action: OperatorMaintenanceAction::Enter,
        token_digest: &digest,
    };
    maintenance.begin_operator_maintenance(command).unwrap();
    assert!(matches!(
        maintenance.begin_operator_maintenance(OperatorMaintenanceCommand {
            request_id: "different",
            ..command
        }),
        Err(MaintenanceStoreError::Conflict)
    ));
    fiber.dispose().await.unwrap();
}
