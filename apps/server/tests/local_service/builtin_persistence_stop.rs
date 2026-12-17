//! 验证启动失败、停机和完成见证缺失时的 SQLite 重新装配。

use super::{
    LocalService, TOKEN,
    builtin_persistence::{
        assert_phase, assert_reattaches_in_maintenance, prepare_pending_reattachment,
    },
    loopback,
};
use core_bootstrap::{BuiltinPersistencePhase, ReasonCode, StatusFile};
use std::{
    fs, io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn ready_stop_keeps_pending_reattachment_for_the_next_server() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    prepare_pending_reattachment(data).await;

    let service = LocalService::open(data, loopback(), TOKEN).await.unwrap();
    assert_eq!(
        StatusFile::new(data).read().unwrap().unwrap().reason_code,
        ReasonCode::BuiltinPersistenceUnavailable
    );
    // 初次轮询监听步骤前，停机条件已经满足。
    service.serve_until(std::future::ready(())).await.unwrap();
    assert_phase(data, 2, BuiltinPersistencePhase::ReattachPending);
    assert_eq!(
        StatusFile::new(data).read().unwrap().unwrap().reason_code,
        ReasonCode::BuiltinPersistenceUnavailable
    );

    assert_reattaches_in_maintenance(data).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn failed_reattachment_does_not_publish_credentials_and_allows_retry() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    prepare_pending_reattachment(data).await;
    let publications = Arc::new(AtomicUsize::new(0));
    let counter = publications.clone();
    let service = LocalService::open(data, loopback(), TOKEN)
        .await
        .unwrap()
        .with_managed_plugin_emergency_credentials(move |_, _, _| {
            counter.fetch_add(1, Ordering::Relaxed);
            Ok(())
        });

    // 保留原备份目录，只让监听前的最终验证遇到非法布局。
    let backups = data.join("backups");
    let parked = data.join("backups-fixture-original");
    fs::create_dir_all(&backups).unwrap();
    fs::rename(&backups, &parked).unwrap();
    fs::write(&backups, b"invalid fixture layout").unwrap();

    let error = tokio::time::timeout(
        Duration::from_secs(15),
        service.serve_until(std::future::pending()),
    )
    .await
    .expect("验证失败后应退出，不能开始受理 HTTP 请求")
    .expect_err("非目录的备份路径必须在监听前验证失败");
    assert_eq!(error.to_string(), "backup directory is unavailable");
    assert_eq!(publications.load(Ordering::Relaxed), 0);
    assert_eq!(
        StatusFile::new(data).read().unwrap().unwrap().reason_code,
        ReasonCode::BuiltinPersistenceUnavailable
    );
    // 离线检查需要先获得实例锁，读到待重新装配即证明锁已释放。
    assert_phase(data, 2, BuiltinPersistencePhase::ReattachPending);

    fs::remove_file(&backups).unwrap();
    fs::rename(&parked, &backups).unwrap();
    assert_reattaches_in_maintenance(data).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn visible_completion_without_witness_rechecks_the_original_primary() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    prepare_pending_reattachment(data).await;
    assert_reattaches_in_maintenance(data).await;

    // 模拟完成记录可见但进程尚未发布见证，同时主库在停机期间被替换。
    fs::remove_file(data.join("builtin-persistence-reattached.sha256")).unwrap();
    assert_phase(data, 2, BuiltinPersistencePhase::ReattachPending);
    let database = data.join("db/codeagent.sqlite");
    let parked = database.with_file_name("original.sqlite");
    fs::rename(&database, &parked).unwrap();
    fs::write(&database, []).unwrap();
    let error = LocalService::open(data, loopback(), TOKEN)
        .await
        .err()
        .expect("不能在完成见证缺失时改用另一份主库");
    assert!(matches!(
        error.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput
    ));
    assert_eq!(fs::read(&database).unwrap(), b"");
    assert_phase(data, 2, BuiltinPersistencePhase::ReattachPending);

    fs::remove_file(&database).unwrap();
    fs::rename(&parked, &database).unwrap();
    assert_reattaches_in_maintenance(data).await;
}
