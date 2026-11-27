//! 用真实 Cordis 与 SQLite 验证主库存活检测、退役和故障停写。

use super::*;
use crate::service::{builtin_runtime::BuiltinRuntime, maintenance_notice::MaintenanceNotices};
use codeagent_plugin_session_management::storage::SqliteStoragePlugin;
use cordis_rs::FiberState;
use core_contracts::PluginId;

fn config(
    data: &std::path::Path,
) -> (
    PrimaryWatchConfig,
    watch::Sender<bool>,
    watch::Receiver<bool>,
    MaintenanceNotices,
) {
    let (shutdown, shutdown_signal) = watch::channel(false);
    let (stop_primary, primary_signal) = watch::channel(false);
    let (publish, notices) = MaintenanceNotices::channel(None);
    let lease = Arc::new(crate::service::lock_data_dir(data).unwrap());
    (
        PrimaryWatchConfig {
            data_dir: data.to_owned(),
            lease,
            shutdown: shutdown_signal,
            stop_primary,
            notices: publish,
        },
        shutdown,
        primary_signal,
        notices,
    )
}

#[tokio::test]
async fn primary_watch_requires_sqlite_and_disposal_completes_its_task() {
    let data = tempfile::tempdir().unwrap();
    let (config, shutdown, primary_signal, notices) = config(data.path());
    let mut runtime = BuiltinRuntime::new();
    let id = PluginId::from(PrimaryWatchService::NAME);
    assert_eq!(
        runtime
            .mount(id.clone(), PrimaryWatchPlugin, config.into())
            .await
            .unwrap(),
        FiberState::Pending
    );
    assert!(runtime.service::<PrimaryWatchService>().is_err());
    runtime
        .mount_service::<_, SqliteStore>(
            SqliteStoragePlugin,
            SqliteStore::open_in_memory().unwrap().with_runtime_health(),
        )
        .await
        .unwrap();
    assert_eq!(
        runtime.settled_state(&id).await.unwrap(),
        Some(FiberState::Active)
    );
    let watch = runtime.service::<PrimaryWatchService>().unwrap();

    assert!(
        tokio::time::timeout(Duration::from_secs(5), runtime.unmount(&id))
            .await
            .unwrap()
            .unwrap()
    );
    // 观察器自身退役只结束本代次，不代表主库故障或进程停止。
    assert!(!*primary_signal.borrow());
    assert!(!*shutdown.borrow());
    assert!(notices.current().is_none());
    // 现有句柄与正常停机共用同一个已完成的 join。
    tokio::time::timeout(Duration::from_millis(100), watch.wait_for_exit())
        .await
        .unwrap();
}

#[tokio::test]
async fn schema_fault_stops_primary_jobs_but_keeps_the_global_listener_signal_open() {
    let data = tempfile::tempdir().unwrap();
    let (config, shutdown, mut primary_signal, notices) = config(data.path());
    let database = data.path().join("primary.sqlite");
    let store = SqliteStore::open(&database).unwrap().with_runtime_health();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, SqliteStore>(SqliteStoragePlugin, store.clone())
        .await
        .unwrap();
    let watch = runtime
        .mount_service::<_, PrimaryWatchService>(PrimaryWatchPlugin, config.into())
        .await
        .unwrap();
    let external = rusqlite::Connection::open(&database).unwrap();
    external
        .execute_batch("DROP INDEX idx_turns_session_state")
        .unwrap();

    tokio::time::timeout(
        Duration::from_secs(5),
        primary_signal.wait_for(|stopped| *stopped),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(store.runtime_fault().is_some());
    assert!(!*shutdown.borrow());
    tokio::time::timeout(Duration::from_secs(5), watch.wait_for_exit())
        .await
        .unwrap();
    assert!(notices.current().is_some());
    assert_eq!(
        StatusFile::new(data.path())
            .read()
            .unwrap()
            .unwrap()
            .reason_code,
        ReasonCode::RuntimeStorageFault
    );
    runtime.shutdown().await.unwrap();
}
