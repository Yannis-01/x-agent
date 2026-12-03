use codeagent_plugin_storage::{
    LocalFileBackend, LocalJsonlBackend, LocalSqliteBackend, StorageConfig,
};
use serde_json::json;
use storage_contracts::storage::{DatabaseOpener, FileBackend, JsonlBackend, StorageError};

/// 同一目标的另一种路径表示不得额外占用执行器或写入器名额。
#[tokio::test]
async fn sdv_aliases_share_coordinator() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("child")).unwrap();
    let alias_dir = root.path().join("child").join("..");
    let db = LocalSqliteBackend::new(StorageConfig {
        max_open_databases: 1,
        ..StorageConfig::default()
    })
    .unwrap();
    let original = db
        .open_database(root.path().join("Records.sqlite"))
        .await
        .unwrap();
    let alias = db
        .open_database(alias_dir.join("Records.sqlite"))
        .await
        .unwrap();
    let case_alias = if root.path().join("records.sqlite").exists() {
        Some(
            db.open_database(alias_dir.join("records.sqlite"))
                .await
                .unwrap(),
        )
    } else {
        None
    };
    original.close().await.unwrap();
    // 剩余的数据库借用仍占有唯一的执行器名额。
    assert!(matches!(
        db.open_database(root.path().join("other.sqlite")).await,
        Err(StorageError::ResourceLimit(_))
    ));
    alias.close().await.unwrap();
    if let Some(alias) = case_alias {
        alias.close().await.unwrap();
    }
    db.close_and_drain().await.unwrap();

    let logs = LocalJsonlBackend::new(StorageConfig {
        max_jsonl_writers: 1,
        jsonl_flush_interval_ms: 1,
        ..StorageConfig::default()
    })
    .unwrap();
    let path = root.path().join("Events.jsonl");
    logs.append_jsonl(path.clone(), json!(1)).await.unwrap();
    logs.append_jsonl(alias_dir.join("Events.jsonl"), json!(2))
        .await
        .unwrap();
    if root.path().join("events.jsonl").exists() {
        logs.append_jsonl(alias_dir.join("events.jsonl"), json!(3))
            .await
            .unwrap();
        assert_eq!(
            logs.read_jsonl(path.clone(), 0, 4).await.unwrap(),
            [json!(1), json!(2), json!(3)]
        );
    } else {
        assert_eq!(
            logs.read_jsonl(path.clone(), 0, 4).await.unwrap(),
            [json!(1), json!(2)]
        );
    }
    logs.close_jsonl(alias_dir.join("Events.jsonl"))
        .await
        .unwrap();
    logs.append_jsonl(root.path().join("other.jsonl"), json!(4))
        .await
        .unwrap();
    logs.close_and_drain().await.unwrap();
}

/// 三种存储介质均支持调用方指定的用户目录及项目目录。
#[tokio::test]
async fn sdv_distinct_locations() {
    let root = tempfile::tempdir().unwrap();
    let files = LocalFileBackend::new(StorageConfig::default()).unwrap();
    let logs = LocalJsonlBackend::new(StorageConfig {
        jsonl_flush_interval_ms: 1,
        ..StorageConfig::default()
    })
    .unwrap();
    let databases = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let mut handles = Vec::new();
    for (name, value) in [("user", 10), ("project-a", 20), ("project-b", 30)] {
        let directory = root.path().join(name);
        std::fs::create_dir(&directory).unwrap();
        let file = directory.join("body");
        let log = directory.join("events.jsonl");
        files.save_file(file.clone(), vec![value]).await.unwrap();
        logs.append_jsonl(log.clone(), json!(value)).await.unwrap();
        handles.push(
            databases
                .open_database(directory.join("records.sqlite"))
                .await
                .unwrap(),
        );
        assert_eq!(files.read_file(file, 0, 1).await.unwrap(), [value]);
        assert_eq!(logs.read_jsonl(log, 0, 1).await.unwrap(), [json!(value)]);
    }
    assert_eq!(handles.len(), 3);
    databases.close_and_drain().await.unwrap();
    logs.close_and_drain().await.unwrap();
    files.close_and_drain().await;
}

/// 资源打开或写入被拒绝后，配额仍可供后续请求使用。
#[tokio::test]
async fn sdv_budget_boundaries() {
    let root = tempfile::tempdir().unwrap();
    let databases = LocalSqliteBackend::new(StorageConfig {
        max_open_databases: 1,
        ..StorageConfig::default()
    })
    .unwrap();
    let first = databases
        .open_database(root.path().join("first.sqlite"))
        .await
        .unwrap();
    let alias = databases
        .open_database(root.path().join("first.sqlite"))
        .await
        .unwrap();
    let second_path = root.path().join("second.sqlite");
    assert!(matches!(
        databases.open_database(second_path.clone()).await,
        Err(StorageError::ResourceLimit(_))
    ));
    assert!(!second_path.exists());
    first.close().await.unwrap();
    assert!(matches!(
        databases.open_database(second_path.clone()).await,
        Err(StorageError::ResourceLimit(_))
    ));
    alias.close().await.unwrap();
    let second = databases.open_database(second_path).await.unwrap();
    second.close().await.unwrap();
    databases.close_and_drain().await.unwrap();

    let logs = LocalJsonlBackend::new(StorageConfig {
        max_jsonl_writers: 1,
        max_jsonl_entry_bytes: 3,
        jsonl_flush_interval_ms: 1,
        ..StorageConfig::default()
    })
    .unwrap();
    let first = root.path().join("first.jsonl");
    let second = root.path().join("second.jsonl");
    // 编码后这一行恰好占三个字节，其中包含换行符。
    logs.append_jsonl(first.clone(), json!(10)).await.unwrap();
    assert!(matches!(
        logs.append_jsonl(second.clone(), json!(1)).await,
        Err(StorageError::ResourceLimit(_))
    ));
    assert!(!second.exists());
    assert!(matches!(
        logs.append_jsonl(first.clone(), json!(100)).await,
        Err(StorageError::ResourceLimit(_))
    ));
    assert_eq!(std::fs::read(&first).unwrap(), b"10\n");
    logs.close_jsonl(first).await.unwrap();
    logs.append_jsonl(second.clone(), json!(2)).await.unwrap();
    assert_eq!(std::fs::read(second).unwrap(), b"2\n");
    logs.close_and_drain().await.unwrap();
}

/// 任何介质收到非法位置时，都不得创建数据文件或同目录的租约文件。
#[tokio::test]
async fn sdv_invalid_path_no_side_effect() {
    let root = tempfile::tempdir().unwrap();
    let missing_parent = root.path().join("absent").join("target");
    let files = LocalFileBackend::new(StorageConfig::default()).unwrap();
    let logs = LocalJsonlBackend::new(StorageConfig::default()).unwrap();
    let db = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    for path in [
        std::path::PathBuf::from("relative"),
        "~/unexpanded".into(),
        root.path().into(),
    ] {
        let saved = files.save_file(path.clone(), vec![1]).await;
        assert!(
            matches!(saved, Err(StorageError::InvalidPath(_))),
            "{path:?}: {saved:?}"
        );
        assert!(matches!(
            logs.append_jsonl(path.clone(), json!(1)).await,
            Err(StorageError::InvalidPath(_))
        ));
        assert!(matches!(
            db.open_database(path).await,
            Err(StorageError::InvalidPath(_))
        ));
    }
    assert!(matches!(
        files.save_file(missing_parent.clone(), vec![1]).await,
        Err(StorageError::FileNotFound)
    ));
    assert!(matches!(
        logs.append_jsonl(missing_parent.clone(), json!(1)).await,
        Err(StorageError::FileNotFound)
    ));
    assert!(matches!(
        db.open_database(missing_parent).await,
        Err(StorageError::FileNotFound)
    ));
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    db.close_and_drain().await.unwrap();
    logs.close_and_drain().await.unwrap();
    files.close_and_drain().await;
}

/// 在连接或创建网络目标之前，拒绝 UNC 路径输入。
#[cfg(windows)]
#[tokio::test]
async fn sdv_network_location_unsupported() {
    let path = std::path::PathBuf::from(r"\\unavailable-storage-test\share\target");
    let files = LocalFileBackend::new(StorageConfig::default()).unwrap();
    let logs = LocalJsonlBackend::new(StorageConfig::default()).unwrap();
    let db = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    assert!(matches!(
        files.save_file(path.clone(), vec![1]).await,
        Err(StorageError::InvalidPath(_))
    ));
    assert!(matches!(
        logs.append_jsonl(path.clone(), json!(1)).await,
        Err(StorageError::InvalidPath(_))
    ));
    assert!(matches!(
        db.open_database(path).await,
        Err(StorageError::InvalidPath(_))
    ));
    db.close_and_drain().await.unwrap();
    logs.close_and_drain().await.unwrap();
    files.close_and_drain().await;
}
