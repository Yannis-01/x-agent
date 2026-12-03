use crate::StorageConfig;
use crate::resource::{ByteBudget, Medium, OperationGate, ResourceKey, ResourceRegistry};
use std::{ffi::OsString, sync::Arc, time::Duration};
use storage_contracts::storage::StorageError;

fn key(medium: Medium, filename: &str) -> ResourceKey {
    ResourceKey::new(medium, (5, 42), OsString::from(filename))
}

fn scoped() -> (Arc<OperationGate>, Arc<ResourceRegistry>) {
    let config = StorageConfig {
        max_open_databases: 1,
        max_jsonl_writers: 1,
        max_pending_operations_per_resource: 2,
        max_queued_bytes_per_resource: 6,
        max_queued_bytes_total: 10,
        max_file_write_bytes: 6,
        max_jsonl_entry_bytes: 6,
        ..StorageConfig::default()
    };
    (OperationGate::new(&config), ResourceRegistry::new())
}

/// 单元测试：累计字节预算的溢出检查。
///
/// # 测试步骤
/// 恰好用满字节预算，确认多一个字节会被拒绝，随后释放预留额度。
#[test]
fn ut_budget_overflow_rejects() {
    let mut budget = ByteBudget::new(usize::MAX);
    budget.reserve(usize::MAX).unwrap();
    assert!(matches!(
        budget.reserve(1),
        Err(StorageError::ResourceLimit(_))
    ));
    budget.release(usize::MAX);
    budget.reserve(1).unwrap();
}

/// 单元测试：排队名额、单资源字节预算及全局字节预算。
///
/// # 测试步骤
/// 用满单资源及整个插件代次的预算，验证超限请求会被拒绝，
/// 再确认命令释放在途许可后，相应容量可以重新使用。
#[test]
fn ut_admission_limits_release_transactionally() {
    let (gate, registry) = scoped();
    let first = registry.acquire(key(Medium::File, "first")).unwrap();
    let second = registry.acquire(key(Medium::File, "second")).unwrap();
    for size in [0, 5, 6] {
        drop(gate.admit(&first, size).unwrap());
    }
    assert!(matches!(
        gate.admit(&first, 7),
        Err(StorageError::ResourceLimit(_))
    ));
    let a = gate.admit(&first, 4).unwrap();
    assert!(matches!(
        gate.admit(&first, 3),
        Err(StorageError::ResourceLimit(_))
    ));
    let b = gate.admit(&first, 2).unwrap();
    assert!(matches!(
        gate.admit(&first, 0),
        Err(StorageError::ResourceLimit(_))
    ));
    let c = gate.admit(&second, 4).unwrap();
    assert!(matches!(
        gate.admit(&second, 1),
        Err(StorageError::ResourceLimit(_))
    ));
    drop((a, b, c));
    drop(gate.admit(&first, 2).unwrap());
    drop(gate.admit(&second, 4).unwrap());
    drop(gate.admit(&first, 6).unwrap());
}

/// 单元测试：插件代次退役与调用方取消等待。
///
/// # 测试步骤
/// 执行任务持有在途许可时丢弃结果接收端；退役应立即
/// 停止接纳新操作，并在执行任务释放在途许可后才报告排空完成。
#[tokio::test]
async fn ut_retirement_drains_worker_owned_permits() {
    let (gate, registry) = scoped();
    let file = registry.acquire(key(Medium::File, "same")).unwrap();
    let owned = gate.admit(&file, 1).unwrap();
    let (reply, waiter) = tokio::sync::oneshot::channel::<()>();
    drop(waiter);
    let mut drain = Box::pin(gate.close_and_drain());
    assert!(
        tokio::time::timeout(Duration::ZERO, &mut drain)
            .await
            .is_err()
    );
    assert!(matches!(gate.admit(&file, 0), Err(StorageError::Closed)));
    assert!(reply.send(()).is_err());
    drop(owned);
    tokio::time::timeout(Duration::from_secs(1), drain)
        .await
        .unwrap();
    let (next, registry) = scoped();
    let reopened = registry.acquire(key(Medium::File, "same")).unwrap();
    drop(next.admit(&reopened, 1).unwrap());
}

/// 单元测试：共享资源身份及按接纳顺序推进的执行凭证。
///
/// # 测试步骤
/// 两次取得同一个资源键，确认两个引用共享队列，
/// 并按接纳顺序取得执行权；不同资源应能独立推进。
#[tokio::test]
async fn ut_registry_coalesces_medium_and_keeps_fifo_order() {
    let (gate, registry) = scoped();
    let first = registry.acquire(key(Medium::File, "a")).unwrap();
    let same = registry.acquire(key(Medium::File, "a")).unwrap();
    let separate_medium = registry.acquire(key(Medium::Jsonl, "a")).unwrap();
    let separate = registry.acquire(key(Medium::File, "b")).unwrap();
    assert!(Arc::ptr_eq(&first, &same));
    assert!(!Arc::ptr_eq(&first, &separate_medium));
    let running = gate.admit(&first, 0).unwrap().ready().await.unwrap();
    let pending = gate.admit(&same, 0).unwrap();
    let independent = gate.admit(&separate, 0).unwrap();
    let mut waiting = Box::pin(pending.ready());
    assert!(
        tokio::time::timeout(Duration::ZERO, &mut waiting)
            .await
            .is_err()
    );
    drop(
        tokio::time::timeout(Duration::from_secs(1), independent.ready())
            .await
            .unwrap()
            .unwrap(),
    );
    drop(running);
    drop(
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap(),
    );
}

/// 单元测试：常驻执行器名额与故障隔离。
///
/// # 测试步骤
/// 占用唯一的数据库名额，确认独立的 JSONL 名额仍可使用，
/// 并确认故障状态会一直保留，直到当前执行器关闭且排空。
#[tokio::test]
async fn ut_resource_lifecycle_releases_only_after_close() {
    let (gate, registry) = scoped();
    let db = registry.acquire(key(Medium::Database, "db")).unwrap();
    let other = registry.acquire(key(Medium::Database, "other")).unwrap();
    let jsonl = registry.acquire(key(Medium::Jsonl, "log")).unwrap();
    let opening = gate.begin_open(&db).unwrap();
    assert!(matches!(
        gate.begin_open(&db),
        Err(StorageError::ResourceBusy)
    ));
    assert!(matches!(
        gate.begin_open(&other),
        Err(StorageError::ResourceLimit(_))
    ));
    drop(gate.begin_open(&jsonl).unwrap());
    drop(opening);
    let mut worker = gate.begin_open(&db).unwrap().opened().unwrap();
    let permit = gate.admit(&db, 0).unwrap();
    worker.fault();
    assert!(matches!(
        gate.admit(&db, 0),
        Err(StorageError::ResourceFaulted)
    ));
    let mut close = Box::pin(worker.close());
    assert!(
        tokio::time::timeout(Duration::ZERO, &mut close)
            .await
            .is_err()
    );
    assert!(matches!(
        gate.begin_open(&other),
        Err(StorageError::ResourceLimit(_))
    ));
    assert!(matches!(
        permit.ready().await,
        Err(StorageError::ResourceFaulted)
    ));
    tokio::time::timeout(Duration::from_secs(1), close)
        .await
        .unwrap();
    drop(worker);
    drop(gate.begin_open(&other).unwrap());
}
