use super::{LocalJsonlBackend, StorageConfig};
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
