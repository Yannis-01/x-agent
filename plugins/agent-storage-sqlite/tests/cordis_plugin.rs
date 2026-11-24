//! SQLite 服务经过真实运行时挂载后的读写与撤回。

use agent_storage_sqlite::{SqliteStoragePlugin, SqliteStore};
use cordis_kernel::{PreparedPlugin, Runtime};
use tokio::runtime::Handle;

#[tokio::test]
async fn storage_plugin_publishes_the_prepared_store_and_withdraws_it_on_dispose() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    assert!(context.try_service::<SqliteStore>().is_err());

    let store = SqliteStore::open_in_memory().unwrap();
    let original = store.clone();
    let fiber = context
        .spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store).unwrap())
        .await
        .unwrap();

    let service = context.try_service::<SqliteStore>().unwrap();
    let now = "2026-11-24T00:00:00Z";
    service.create_workspace("w", "u", "w", "p", now).unwrap();
    original
        .create_session("s", "w", "c", "2027-02-22T00:00:00Z", now)
        .unwrap();

    fiber.dispose().await.unwrap();
    assert!(context.try_service::<SqliteStore>().is_err());
}
