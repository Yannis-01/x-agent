use codeagent_plugin_storage::{LocalFileBackend, StorageConfig};
use storage_contracts::storage::{FileBackend, StorageError};

/// 覆盖操作排队执行时，并发读取始终得到某一个完整文件版本。
#[tokio::test]
async fn sdv_file_versions_are_complete() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("versions.bin");
    let backend = std::sync::Arc::new(LocalFileBackend::new(StorageConfig::default()).unwrap());
    backend
        .save_file(path.clone(), vec![0; 65_536])
        .await
        .unwrap();
    let mut jobs = tokio::task::JoinSet::new();
    for value in 1..=16 {
        let backend = backend.clone();
        let path = path.clone();
        jobs.spawn(async move {
            let (written, read) = tokio::join!(
                backend.save_file(path.clone(), vec![value; 65_536]),
                backend.read_file(path, 0, 65_536)
            );
            assert_eq!(written.unwrap(), 65_536);
            let bytes = read.unwrap();
            assert_eq!(bytes.len(), 65_536);
            assert!(bytes.iter().all(|byte| *byte == bytes[0]));
            assert!(bytes[0] <= 16);
        });
    }
    while let Some(job) = jobs.join_next().await {
        job.unwrap();
    }
    let final_bytes = backend.read_file(path, 0, 65_536).await.unwrap();
    assert!((1..=16).contains(&final_bytes[0]));
    assert!(final_bytes.iter().all(|byte| *byte == final_bytes[0]));
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    backend.close_and_drain().await;
}

/// 集成验收：在调用方指定的多个位置保存内容。
///
/// # 测试步骤
/// 在三个不同目录下保存相同文件名，分别读回各自的内容。
#[tokio::test]
async fn sdv_distinct_locations() {
    let locations = [
        (tempfile::tempdir().unwrap(), b"user".as_slice()),
        (tempfile::tempdir().unwrap(), b"A".as_slice()),
        (tempfile::tempdir().unwrap(), b"B".as_slice()),
    ];
    let files = LocalFileBackend::new(StorageConfig::default()).unwrap();
    for (directory, bytes) in &locations {
        let path = directory.path().join("data.bin");
        assert_eq!(
            files.save_file(path, bytes.to_vec()).await.unwrap(),
            bytes.len() as u64
        );
    }
    for (directory, bytes) in &locations {
        assert_eq!(
            files
                .read_file(directory.path().join("data.bin"), 0, 8)
                .await
                .unwrap(),
            *bytes
        );
    }
}

/// 集成验收：路径等价表示与完整文件版本读取。
///
/// # 测试步骤
/// 通过两种等价路径覆盖同一目标，检查读取结果及最终文件内容。
#[tokio::test]
async fn sdv_aliases_share_coordinator() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("child")).unwrap();
    let files = LocalFileBackend::new(StorageConfig::default()).unwrap();
    let path = directory.path().join("data.bin");
    let alias = directory.path().join("child").join("..").join("data.bin");
    let a = vec![b'A'; 65_536];
    let b = vec![b'B'; 65_536];
    files
        .save_file(path.clone(), b"old".to_vec())
        .await
        .unwrap();
    let (write_a, write_b, read) = tokio::join!(
        files.save_file(path.clone(), a.clone()),
        files.save_file(alias, b.clone()),
        files.read_file(path.clone(), 0, 65_536),
    );
    assert_eq!(write_a.unwrap(), 65_536);
    assert_eq!(write_b.unwrap(), 65_536);
    let read = read.unwrap();
    assert!(read == b"old" || read == a || read == b);
    let final_value = std::fs::read(path).unwrap();
    assert!(final_value == a || final_value == b);
}

/// 集成验收：非法路径及不支持的目标类型。
///
/// # 测试步骤
/// 拒绝相对路径、目录目标及具有多个硬链接的文件目标。
#[tokio::test]
async fn sdv_invalid_path_no_side_effect() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target");
    let alias = directory.path().join("alias");
    std::fs::write(&target, b"old").unwrap();
    std::fs::hard_link(&target, &alias).unwrap();
    let files = LocalFileBackend::new(StorageConfig::default()).unwrap();
    for invalid in [
        "relative.bin".into(),
        "~/invalid.bin".into(),
        directory.path().into(),
        alias,
    ] {
        let error = files.save_file(invalid, b"new".to_vec()).await.unwrap_err();
        assert!(matches!(error, StorageError::InvalidPath(_)), "{error:?}");
    }
    assert_eq!(std::fs::read(target).unwrap(), b"old");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}

/// 集成验收：按字节范围读取及覆盖写入的配额限制。
///
/// # 测试步骤
/// 检查范围读取的边界，并确认被拒绝的请求不会修改已保存的字节。
#[tokio::test]
async fn sdv_file_ranges() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data.bin");
    let files = LocalFileBackend::new(StorageConfig {
        max_read_bytes: 3,
        max_file_write_bytes: 6,
        ..StorageConfig::default()
    })
    .unwrap();
    assert_eq!(
        files
            .save_file(path.clone(), b"abcde".to_vec())
            .await
            .unwrap(),
        5
    );
    assert_eq!(
        files
            .save_file(path.clone(), b"abcdef".to_vec())
            .await
            .unwrap(),
        6
    );
    assert!(matches!(
        files.save_file(path.clone(), b"abcdefg".to_vec()).await,
        Err(StorageError::ResourceLimit(_))
    ));
    assert_eq!(files.read_file(path.clone(), 2, 3).await.unwrap(), b"cde");
    assert_eq!(files.read_file(path.clone(), 9, 3).await.unwrap(), b"");
    assert_eq!(files.read_file(path.clone(), 0, 0).await.unwrap(), b"");
    assert!(matches!(
        files.read_file(path, 0, 4).await,
        Err(StorageError::ResourceLimit(_))
    ));
}

/// 集成验收：文件存在性检查及重复删除的幂等行为。
///
/// # 测试步骤
/// 检查文件存在与缺失两种状态，并确认不支持的目标类型会返回错误。
#[tokio::test]
async fn sdv_file_exists_delete() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data.bin");
    let files = LocalFileBackend::new(StorageConfig::default()).unwrap();
    assert!(!files.file_exists(path.clone()).await.unwrap());
    files.save_file(path.clone(), vec![]).await.unwrap();
    assert!(files.file_exists(path.clone()).await.unwrap());
    files.delete_file(path.clone()).await.unwrap();
    files.delete_file(path.clone()).await.unwrap();
    assert!(!files.file_exists(path.clone()).await.unwrap());
    assert!(matches!(
        files.read_file(path.clone(), 0, 1).await,
        Err(StorageError::FileNotFound)
    ));
    assert!(matches!(
        files.file_exists(directory.path().into()).await,
        Err(StorageError::InvalidPath(_))
    ));
    files.close_and_drain().await;
    assert!(matches!(
        files.file_exists(path).await,
        Err(StorageError::Closed)
    ));
}

#[cfg(windows)]
#[tokio::test]
async fn sdv_file_rejected_replacement_cleans_staging_file() {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data.bin");
    std::fs::write(&path, b"old").unwrap();
    let stored = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path)
        .unwrap();
    let backend = LocalFileBackend::new(StorageConfig::default()).unwrap();
    let error = backend
        .save_file(path.clone(), b"new".to_vec())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            StorageError::UnknownState {
                stage: storage_contracts::storage::StorageStage::Publish,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"old");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);

    drop(stored);
    assert_eq!(
        backend
            .save_file(path.clone(), b"new".to_vec())
            .await
            .unwrap(),
        3
    );
    assert_eq!(std::fs::read(path).unwrap(), b"new");
}
