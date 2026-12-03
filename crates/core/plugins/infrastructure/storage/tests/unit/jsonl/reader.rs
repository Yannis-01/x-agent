use super::*;
use serde_json::json;
use storage_contracts::storage::JsonlBackend;

#[path = "../../support/mod.rs"]
mod support;
use support::{child_channel, receive, send, start_worker};

/// 单元测试：精确控制另一进程在读取与状态复核之间修改文件。
#[tokio::test]
async fn ut_jsonl_process_change_retries_once() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("changing.jsonl");
    std::fs::write(&path, b"0\n").unwrap();
    let (mut worker, mut channel) =
        start_worker("jsonl::reader::tests::storage_reader_child", &path).await;
    receive(&mut channel, "ready");
    let target = BoundTarget::open(path.clone()).unwrap();
    let mut attempts = 0;
    let result = read_stable_with(&target, 0, 10, &StorageConfig::default(), || {
        attempts += 1;
        send(channel.get_mut(), "append");
        receive(&mut channel, "appended");
    });
    assert!(matches!(result, Err(StorageError::ResourceBusy)));
    assert_eq!(attempts, 2);
    assert_eq!(std::fs::read(&path).unwrap(), b"0\n1\n2\n");
    let mut attempts = 0;
    let result = read_stable_with(&target, 0, 10, &StorageConfig::default(), || {
        attempts += 1;
        if attempts == 1 {
            send(channel.get_mut(), "append");
            receive(&mut channel, "appended");
        }
    })
    .unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(result, [json!(0), json!(1), json!(2), json!(3)]);
    assert_eq!(
        read_stable(&target, 0, 10, &StorageConfig::default()).unwrap(),
        [json!(0), json!(1), json!(2), json!(3)]
    );
    send(channel.get_mut(), "close");
    receive(&mut channel, "closed");
    assert!(worker.0.wait().unwrap().success());
}

#[tokio::test]
async fn storage_reader_child() {
    let Some((mut channel, path)) = child_channel() else {
        return;
    };
    let writer = crate::LocalJsonlBackend::new(StorageConfig {
        jsonl_flush_interval_ms: 1,
        ..StorageConfig::default()
    })
    .unwrap();
    send(channel.get_mut(), "ready");
    for value in 1..=3 {
        receive(&mut channel, "append");
        writer
            .append_jsonl(path.clone(), json!(value))
            .await
            .unwrap();
        send(channel.get_mut(), "appended");
    }
    receive(&mut channel, "close");
    writer.close_and_drain().await.unwrap();
    send(channel.get_mut(), "closed");
}
