//! 写入队列的单元验证：额度调节的数学、满了等待的背压语义和关闭清尾。

use super::*;

fn entry(key: &str) -> WriteEntry {
    WriteEntry {
        request: BatchAppend {
            workspace: Some("/q".into()),
            publication_key: key.into(),
            issued_at: 0,
            input: core_contracts::sse_event::EventAppendInput::new(
                "message.part.delta",
                Some("s".into()),
                serde_json::json!({"k": key}),
            ),
        },
        reply: None,
        on_commit: None,
        approx_bytes: 64,
        queued_at: std::time::Instant::now(),
    }
}

fn queue(capacity: usize) -> Arc<BoundedQueue> {
    BoundedQueue::new(capacity, Arc::new(WriterStats::default()))
}

#[test]
fn credit_warmup_does_not_adjust_capacity() {
    let mut credit = CreditController::new(16, 1024, std::time::Duration::from_millis(250));
    for _ in 0..8 {
        assert_eq!(
            credit.observe_batch(1, std::time::Duration::from_millis(1)),
            1024
        );
    }
    assert_eq!(credit.rate(), 1000.0);
}

#[test]
fn credit_converges_to_drain_rate_times_target_wait() {
    // 排空速率 1000 条/秒、目标等待 250ms → 额度 250。
    let mut credit = CreditController::new(16, 1024, std::time::Duration::from_millis(250));
    for _ in 0..64 {
        credit.observe_batch(10, std::time::Duration::from_millis(10));
    }
    assert_eq!(credit.rate(), 1000.0);
    assert!(credit.observe_batch(10, std::time::Duration::from_millis(10)) <= 262);
}

#[test]
fn credit_clamps_between_bounds() {
    // 慢盘：速率 10 条/秒 → 目标额度 2.5，被下限拦住。
    let mut credit = CreditController::new(16, 1024, std::time::Duration::from_millis(250));
    for _ in 0..64 {
        credit.observe_batch(1, std::time::Duration::from_millis(100));
    }
    let capacity = credit.observe_batch(1, std::time::Duration::from_millis(100));
    assert_eq!(capacity, 16);
    // 快盘：速率 100k 条/秒 → 目标额度 25000，被上限拦住。
    let mut credit = CreditController::new(16, 1024, std::time::Duration::from_millis(250));
    for _ in 0..64 {
        credit.observe_batch(1000, std::time::Duration::from_millis(10));
    }
    let capacity = credit.observe_batch(1000, std::time::Duration::from_millis(10));
    assert_eq!(capacity, 1024);
}

#[test]
fn credit_steps_are_limited_to_avoid_oscillation() {
    // 从 1024 起步，单次最多降 25%：极端慢速率也要多轮才到下限。
    let mut credit = CreditController::new(16, 1024, std::time::Duration::from_millis(1));
    for _ in 0..8 {
        credit.observe_batch(1, std::time::Duration::from_secs(1));
    }
    let capacity = credit.observe_batch(1, std::time::Duration::from_secs(1));
    assert!(capacity >= 768, "single step must not collapse capacity: {capacity}");
}

#[test]
fn full_queue_blocks_publishers_until_space_is_released() {
    let queue = queue(2);
    // 先占满容量。
    queue.push_blocking(entry("a")).unwrap();
    queue.push_blocking(entry("b")).unwrap();
    let waiting = queue.clone();
    let publisher = std::thread::spawn(move || {
        // 满了：这里必须等待而不是报错。
        waiting.push_blocking(entry("c")).unwrap();
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!publisher.is_finished(), "publisher must wait while full");
    // 模拟写线程：先取走一批（容量真正腾出），再广播释放。
    let drained = queue.pop_batch(8, usize::MAX).unwrap();
    assert_eq!(drained.len(), 2);
    queue.release_space();
    publisher.join().unwrap();
    let batch = queue.pop_batch(8, usize::MAX).unwrap();
    assert_eq!(batch.len(), 1);
}

#[test]
fn closed_queue_rejects_publishers_and_drains_remaining() {
    let queue = queue(4);
    queue.push_blocking(entry("a")).unwrap();
    queue.push_blocking(entry("b")).unwrap();
    queue.close();
    assert!(matches!(
        queue.push_blocking(entry("c")),
        Err(core_contracts::sse_event::EventAppendError::Unavailable)
    ));
    // 已入队的照常取走，随后写线程应退出。
    let drained = queue.pop_batch(8, usize::MAX).unwrap();
    assert_eq!(drained.len(), 2);
    assert!(queue.pop_batch(8, usize::MAX).is_none());
}

#[test]
fn capacity_growth_releases_waiting_publishers() {
    let queue = queue(2);
    queue.push_blocking(entry("a")).unwrap();
    queue.push_blocking(entry("b")).unwrap();
    let waiting = queue.clone();
    let publisher = std::thread::spawn(move || {
        waiting.push_blocking(entry("c")).unwrap();
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    // 扩容放行等待者。
    queue.set_capacity(8);
    publisher.join().unwrap();
    assert_eq!(queue.pop_batch(8, usize::MAX).unwrap().len(), 3);
}
