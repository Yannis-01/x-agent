use super::{LocalJsonlBackend, StorageConfig};
use crate::resource::lock;
use core_contracts::storage::JsonlBackend as _;
use std::time::Duration;

#[tokio::test]
async fn ut_retirement_flushes_pending_appends_without_waiting_for_the_batch_timer() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let backend = LocalJsonlBackend::new(StorageConfig {
        jsonl_flush_interval_ms: 30_000,
        ..StorageConfig::default()
    })
    .unwrap();
    let (target, key, entry, _binding) = backend.bind(path.clone()).await.unwrap();
    let writer = backend
        .start_writer(target, &entry, key, None)
        .await
        .unwrap();
    let response = writer
        .append(
            &backend.gate,
            b"1\n".to_vec(),
            backend.gate.reserve_payload(2).unwrap(),
        )
        .unwrap();
    // 已接纳的追加请求现在由执行任务持有。调用方放弃等待后，
    // 请求仍须纳入本代次的排空范围，退役也不应等到较长的合批定时器到期。
    drop(response);
    tokio::time::timeout(Duration::from_secs(2), backend.close_and_drain())
        .await
        .expect("retirement should flush the batch")
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"1\n");
}

/// 调用方在关闭指令送达后放弃等待，登记项仍须被移除。
#[tokio::test]
async fn ut_cancelled_close_releases_the_path_for_new_writers() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let backend = std::sync::Arc::new(LocalJsonlBackend::new(StorageConfig::default()).unwrap());
    core_contracts::storage::JsonlBackend::append_jsonl(
        backend.as_ref(),
        path.clone(),
        serde_json::json!({"n": 1}),
    )
    .await
    .unwrap();
    // 一个尚未确认的追加让执行任务留在合批阶段，关闭指令送达后不会立即完成。
    let pending = tokio::spawn({
        let (backend, path) = (backend.clone(), path.clone());
        async move {
            core_contracts::storage::JsonlBackend::append_jsonl(
                backend.as_ref(),
                path,
                serde_json::json!({"n": 2}),
            )
            .await
        }
    });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    let closing = tokio::spawn({
        let (backend, path) = (backend.clone(), path.clone());
        async move { backend.close_jsonl(path).await }
    });
    // 等到写入器确实收到 Close，再放弃调用方的等待。
    tokio::time::timeout(Duration::from_secs(2), async {
        while !lock(&backend.writers)
            .values()
            .next()
            .is_some_and(|w| w.is_closing())
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("close should reach the writer");
    closing.abort();
    let _ = closing.await;
    core_contracts::storage::JsonlBackend::append_jsonl(
        backend.as_ref(),
        path.clone(),
        serde_json::json!({"n": 3}),
    )
    .await
    .unwrap();
    pending.await.unwrap().unwrap();
    backend.close_and_drain().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n"
    );
}
