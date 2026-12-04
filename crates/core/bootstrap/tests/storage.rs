use core_bootstrap::LocalService;
use std::future::ready;
use storage_contracts::storage::StorageError;

/// SDV for Core startup, the mounted storage service, and shutdown.
/// # Brief
/// Open Core without a Profile, use all three storage media, and retire the handle.
#[tokio::test]
async fn startup_mounts_storage_service_for_three_media_until_shutdown() {
    let workspace = tempfile::tempdir().unwrap();
    let service_data = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &service_data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
    )
    .await
    .unwrap();
    let storage = service.storage().expect("Core mounted codeagent.storage");

    let file = workspace.path().join("note.txt");
    assert_eq!(
        storage
            .save_file(file.clone(), b"body".to_vec())
            .await
            .unwrap(),
        4
    );
    assert_eq!(
        storage.read_file(file.clone(), 0, 16).await.unwrap(),
        b"body"
    );

    let log = workspace.path().join("events.jsonl");
    storage
        .append_jsonl(log.clone(), serde_json::json!({"n": 1}))
        .await
        .unwrap();
    assert_eq!(
        storage.read_jsonl(log, 0, 8).await.unwrap(),
        [serde_json::json!({"n": 1})]
    );

    let database = workspace.path().join("records.sqlite");
    let handle = storage.open_database(database).await.unwrap();
    handle.close().await.unwrap();

    service.serve_until(ready(())).await.unwrap();
    let stale = storage.file_exists(file.clone()).await;
    assert!(matches!(stale, Err(StorageError::Closed)));
}
