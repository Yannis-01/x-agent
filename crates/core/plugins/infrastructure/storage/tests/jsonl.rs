use codeagent_plugin_storage::{LocalJsonlBackend, StorageConfig};
use serde_json::json;
use storage_contracts::storage::{JsonlBackend, StorageError};

fn log() -> LocalJsonlBackend {
    LocalJsonlBackend::new(StorageConfig {
        jsonl_flush_interval_ms: 5,
        ..StorageConfig::default()
    })
    .unwrap()
}

/// 集成验收：各追加独立确认，以及通过屏障完成前序请求的持久化。
///
/// # 测试步骤
/// 通过屏障确认前序追加完成，关闭写入器后再重新打开。
#[tokio::test]
async fn sdv_jsonl_close_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let backend = log();
    backend
        .append_jsonl(path.clone(), json!({"seq": 0}))
        .await
        .unwrap();
    let (append, flush) = tokio::join!(
        backend.append_jsonl(path.clone(), json!({"seq": 1})),
        backend.flush_jsonl(path.clone()),
    );
    append.unwrap();
    flush.unwrap();
    backend.close_jsonl(path.clone()).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"{\"seq\":0}\n{\"seq\":1}\n");
    backend
        .append_jsonl(path.clone(), json!({"seq": 2}))
        .await
        .unwrap();
    assert_eq!(
        backend.read_jsonl(path.clone(), 1, 2).await.unwrap(),
        [json!({"seq": 1}), json!({"seq": 2})]
    );
    backend.close_and_drain().await.unwrap();
    assert!(matches!(
        backend.append_jsonl(path, json!(false)).await,
        Err(StorageError::Closed)
    ));
}

/// 集成验收：未完成尾行及新追加前的自动恢复。
///
/// # 测试步骤
/// 读取报告未完成尾行并保留原字节；追加前的恢复
/// 只截断未完成尾行；已完整结束但格式错误的行仍须报错。
#[tokio::test]
async fn sdv_jsonl_append_repairs_tail() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let backend = log();
    std::fs::write(&path, b"1\n2").unwrap();
    assert!(matches!(
        backend.read_jsonl(path.clone(), 0, 20).await,
        Err(StorageError::RecoveryRequired { offset: 2 })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"1\n2");
    backend.append_jsonl(path.clone(), json!(3)).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"1\n3\n");
    backend.close_jsonl(path.clone()).await.unwrap();
    std::fs::write(&path, b"1\n{oops}\n2").unwrap();
    assert!(matches!(
        backend.append_jsonl(path.clone(), json!(3)).await,
        Err(StorageError::Json { .. })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"1\n{oops}\n2");
}

/// 集成验收：显式发起的独占尾行修复。
///
/// # 测试步骤
/// 构造未完成尾行，核验原长度、保留长度和移除字节数。
#[tokio::test]
async fn sdv_jsonl_tail_repair() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let backend = log();
    std::fs::write(&path, b"[\"kept\"]\n{\"truncated\"").unwrap();
    let result = backend.repair_jsonl_tail(path.clone()).await.unwrap();
    assert_eq!(result.retained_bytes, 9);
    assert_eq!(result.removed_bytes, 12);
    assert_eq!(result.original_bytes, 21);
    assert_eq!(std::fs::read(path).unwrap(), b"[\"kept\"]\n");
}

#[tokio::test]
async fn sdv_jsonl_read_limits() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    std::fs::write(&path, b"10\n20\n").unwrap();
    let backend = LocalJsonlBackend::new(StorageConfig {
        max_query_rows: 2,
        max_read_bytes: 5,
        max_jsonl_entry_bytes: 4,
        ..StorageConfig::default()
    })
    .unwrap();
    assert_eq!(
        backend.read_jsonl(path.clone(), 1, 1).await.unwrap(),
        [json!(20)]
    );
    assert!(matches!(
        backend.read_jsonl(path.clone(), 0, 2).await,
        Err(StorageError::ResourceLimit("JSONL read bytes"))
    ));
    assert!(matches!(
        backend.read_jsonl(path.clone(), 0, 3).await,
        Err(StorageError::ResourceLimit("JSONL read records"))
    ));
    std::fs::write(&path, b"1000\n").unwrap();
    assert!(matches!(
        backend.read_jsonl(path.clone(), 0, 1).await,
        Err(StorageError::ResourceLimit("JSONL physical line"))
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"1000\n");
}

/// 被拒绝的追加请求及损坏的完整行均不得触发尾部截断。
#[tokio::test]
async fn sdv_jsonl_rejected_append_does_not_repair() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tail.jsonl");
    let backend = LocalJsonlBackend::new(StorageConfig {
        max_jsonl_entry_bytes: 3,
        jsonl_flush_interval_ms: 1,
        ..StorageConfig::default()
    })
    .unwrap();
    std::fs::write(&path, b"1\nunfinished").unwrap();
    assert!(matches!(
        backend.append_jsonl(path.clone(), json!(100)).await,
        Err(StorageError::ResourceLimit(_))
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"1\nunfinished");
    assert!(matches!(
        backend.append_jsonl(path.clone(), json!(2)).await,
        Err(StorageError::ResourceLimit(_))
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"1\nunfinished");
    backend.close_jsonl(path.clone()).await.unwrap();
    std::fs::write(&path, b"1\nx\n2").unwrap();
    assert!(matches!(
        backend.read_jsonl(path.clone(), 0, 3).await,
        Err(StorageError::Json { offset: 2, .. })
    ));
    assert!(matches!(
        backend.repair_jsonl_tail(path.clone()).await,
        Err(StorageError::Json { offset: 2, .. })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"1\nx\n2");
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：读取端无法解析的记录在写入前被拒绝。
#[tokio::test]
async fn sdv_jsonl_rejects_records_the_reader_cannot_parse() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let backend = log();
    let mut deep = json!(0);
    for _ in 0..200 {
        deep = json!([deep]);
    }
    assert!(matches!(
        backend.append_jsonl(path.clone(), deep).await,
        Err(StorageError::Json { .. })
    ));
    assert!(!path.exists());
    backend
        .append_jsonl(path.clone(), json!({"n": 1}))
        .await
        .unwrap();
    assert_eq!(backend.read_jsonl(path, 0, 10).await.unwrap().len(), 1);
}

/// 集成验收：目标是目录时不留下租约文件，目标修正后可正常追加。
#[tokio::test]
async fn sdv_jsonl_invalid_target_leaves_no_lease() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    std::fs::create_dir(&path).unwrap();
    let backend = log();
    assert!(matches!(
        backend.append_jsonl(path.clone(), json!({"n": 1})).await,
        Err(StorageError::InvalidPath(_))
    ));
    let mut entries: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, [path.file_name().unwrap().to_owned()]);
    std::fs::remove_dir(&path).unwrap();
    backend
        .append_jsonl(path.clone(), json!({"n": 2}))
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"n\":2}\n");
}
