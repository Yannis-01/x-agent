use super::super::service::SseEventBusBackend;
use super::EventBus;
use crate::sse_event_bus::EventBusOptions;
use agent_event_journal::EventView;
use core_contracts::sse_event::{EventAppendError, EventAppendInput};

#[test]
fn confirmed_events_are_ordered_and_stored_without_subscribers() {
    let bus = EventBus::new(Default::default()).unwrap();
    let journal_id = bus.journal().identity();
    for index in 1..=3 {
        let receipt = bus
            .append_with_observer(
                None,
                format!("ordered:{index}"),
                time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
                EventAppendInput::new(
                    "process.updated",
                    None,
                    serde_json::json!({"n": index}),
                ),
                None,
            )
            .unwrap();
        assert_eq!(receipt.event.id, format!("{journal_id}:{index}"));
    }
    let records = bus
        .journal()
        .read(&EventView::global(None), 0, 64)
        .unwrap()
        .records;
    assert_eq!(
        records
            .iter()
            .map(|record| record.event.sequence)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}

#[test]
fn incremental_events_share_the_durable_workspace_log() {
    let bus = EventBus::new(Default::default()).unwrap();
    let workspace = "C:/project".to_owned();
    let mut subscriber = bus.subscribe();
    let receipt = bus
        .append_publication(
            Some(workspace.clone()),
            "execution:delta:1".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new(
                "message.part.delta",
                Some("session-without-sql-row".into()),
                serde_json::json!({"text": "hello"}),
            ),
        )
        .unwrap();
    assert_eq!(subscriber.blocking_recv().unwrap().id, receipt.event.id);
    let replay = bus
        .journal()
        .read(&EventView::workspace(workspace), 0, 64)
        .unwrap();
    assert_eq!(replay.records[0].event.id, receipt.event.id);
    assert!(
        bus.journal()
            .read(&EventView::workspace("C:/other".into()), 0, 64)
            .unwrap()
            .records
            .is_empty()
    );
}

#[test]
fn restarting_the_bus_changes_legacy_epoch_without_changing_durable_identity() {
    let journal = std::sync::Arc::new(agent_event_journal::EventJournal::temporary().unwrap());
    let first = EventBus::new(super::EventBusOptions {
        journal: Some(journal.clone()),
        ..Default::default()
    })
    .unwrap();
    let second = EventBus::new(super::EventBusOptions {
        journal: Some(journal),
        ..Default::default()
    })
    .unwrap();
    assert_ne!(first.current_epoch(), second.current_epoch());
    assert_eq!(first.epoch(), first.current_epoch());
    assert_eq!(first.journal().identity(), second.journal().identity());
    assert_eq!(first.current_event_id(), second.current_event_id());
}

#[test]
fn missing_session_binding_is_rejected_instead_of_becoming_global() {
    let bus = EventBus::new(Default::default()).unwrap();
    assert!(matches!(
        bus.append_with_observer(
            None,
            "binding:0".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new(
                "session.updated",
                Some("unknown".into()),
                serde_json::json!({"directory": "C:/project"})
            ),
            None,
        ),
        Err(EventAppendError::InvalidContext)
    ));
    assert_eq!(bus.journal().position(), 0);
}

#[tokio::test]
async fn retired_bus_rejects_new_events_and_keeps_confirmed_records() {
    let bus = EventBus::new(Default::default()).unwrap();
    bus.append_with_observer(
        None,
        "retire:0".into(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
        EventAppendInput::new(
            "process.updated",
            None,
            serde_json::json!({}),
        ),
        None,
    )
    .unwrap();
    bus.retire().await;
    assert!(matches!(
        bus.append_with_observer(
            None,
            "retire:1".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new(
                "process.updated",
                None,
                serde_json::json!({})
            ),
            None,
        ),
        Err(EventAppendError::Retired)
    ));
    assert_eq!(bus.journal().position(), 1);
}

fn publication_input(index: usize) -> EventAppendInput {
    EventAppendInput::new(
        "message.part.delta",
        Some("queue-session".into()),
        serde_json::json!({"index": index}),
    )
}

#[test]
fn same_source_publishes_stay_in_call_order() {
    // 保序回归：同一来源连续 32 次发布，落盘序号与调用顺序一致。
    let bus = EventBus::new(Default::default()).unwrap();
    let journal = bus.journal();
    let issued = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
    for index in 0..32 {
        bus.append_publication(
            Some("/queue".into()),
            format!("order:{index}"),
            issued + index as i64,
            publication_input(index),
        )
        .unwrap();
    }
    let page = journal
        .read(&EventView::workspace("/queue".into()), 0, 64)
        .unwrap();
    assert_eq!(page.records.len(), 32);
    let sequences: Vec<u64> = page.records.iter().map(|r| r.event.sequence).collect();
    let sorted = {
        let mut copy = sequences.clone();
        copy.sort_unstable();
        copy
    };
    assert_eq!(sequences, sorted, "sequences must match call order");
}

#[test]
fn fire_and_forget_bursts_wait_when_full_and_all_commit() {
    // 满了就等（背压）：用只睡一次的监听器卡住首个批次，制造满队；
    // 发布方必须等待容量而不是被拒收，最终全部落盘。
    let bus = EventBus::new(EventBusOptions {
        write_queue_capacity: 4,
        write_queue_min_capacity: 4,
        ..Default::default()
    })
    .unwrap();
    let slept = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gate = slept.clone();
    bus.add_listener(Box::new(move |_| {
        if !gate.swap(true, std::sync::atomic::Ordering::AcqRel) {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }));
    let journal = bus.journal();
    let issued = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
    for index in 0..200 {
        bus.enqueue_publication(
            agent_event_journal::BatchAppend {
                workspace: Some("/queue".into()),
                publication_key: format!("burst:{index}"),
                issued_at: issued,
                input: publication_input(index),
            },
            None,
        )
        .unwrap();
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while journal.position() < 200 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(journal.position(), 200, "all burst events must commit");
    let stats = bus.write_queue_stats();
    assert_eq!(stats.committed, 200);
    assert_eq!(stats.queued, 0);
    assert!(stats.waits > 0, "backpressure must have engaged at least once");
    let page = journal
        .read(&EventView::workspace("/queue".into()), 0, 256)
        .unwrap();
    assert_eq!(page.records.len(), 200);
}

#[tokio::test]
async fn accepted_appends_wait_for_durable_commit() {
    use crate::sse_event_bus::SseEventBusService;
    let bus = EventBus::new(Default::default()).unwrap();
    let service = SseEventBusService::new(bus.clone());
    // 身份路径发布无会话的进程级事件。
    let global = |index: usize| {
        EventAppendInput::new(
            "server.reloaded",
            None,
            serde_json::json!({"index": index}),
        )
    };
    let journal = bus.journal();
    assert!(matches!(
        service.accept_sync(None, "global:0".into(), 0, global(0)),
        Err(EventAppendError::InvalidContext)
    ));
    assert_eq!(journal.position(), 0);
    service
        .register_catalog("server.reloaded", crate::sse_event_bus::EventVisibility::Process)
        .unwrap();
    for index in 0..8 {
        let receipt = service
            .accept_sync(
                None,
                format!("global:{}", index + 1),
                time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
                global(index),
            )
            .unwrap();
        assert_eq!(receipt.event.sequence, index as u64 + 1);
        assert_eq!(journal.position(), receipt.event.sequence);
    }
    // 批次统计在最后一条回执送达后更新。
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while bus.write_queue_stats().committed < 8 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(bus.write_queue_stats().committed, 8);
}

#[tokio::test]
async fn retired_bus_rejects_queued_and_new_requests() {
    let bus = EventBus::new(Default::default()).unwrap();
    bus.retire().await;
    let error = bus
        .append_publication(
            Some("/queue".into()),
            "after-retire".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            publication_input(0),
        )
        .unwrap_err();
    assert!(matches!(error, EventAppendError::Retired));
}

/// 统一写入队列的吞吐压测。默认不运行，执行方式：
/// `cargo test -p codeagent-plugin-sdk-integration --lib --release -- --ignored bench_write_queue --nocapture`
#[test]
#[ignore]
fn bench_write_queue_throughput() {
    for (label, in_flight, payload_bytes) in [
        ("serial", 1, 64),
        ("burst", 1024, 64),
        ("large_payload", 128, 4096),
    ] {
        let bus = EventBus::new(Default::default()).unwrap();
        let journal = bus.journal();
        let issued = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
        let text = "x".repeat(payload_bytes);
        let total = 20_000u64;
        let started = std::time::Instant::now();
        let mut rejected = 0u64;
        let mut next = 0u64;
        let mut batch: Vec<agent_event_journal::BatchAppend> = Vec::new();
        let mut sent = 0u64;
        while sent < total {
            while batch.len() < in_flight && next < total {
                batch.push(agent_event_journal::BatchAppend {
                    workspace: Some("/bench".into()),
                    publication_key: format!("bench:{next}"),
                    issued_at: issued,
                    input: EventAppendInput::new(
                        "message.part.delta",
                        Some("bench-session".into()),
                        serde_json::json!({"index": next, "text": text}),
                    ),
                });
                next += 1;
            }
            for request in batch.drain(..) {
                // 满了就等：过载走背压，不拒收。
                if bus
                    .enqueue_publication(request, None)
                    .map(|_| ())
                    .is_err()
                {
                    rejected += 1;
                }
                sent += 1;
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while journal.position() < sent && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        let elapsed = started.elapsed();
        let stats = bus.write_queue_stats();
        println!(
            "QUEUE-BENCH {label}: total={total} in_flight={in_flight} payload={payload_bytes}B \
             committed={} batches={} waits={} rejected={rejected} seconds={:.2} per_second={:.0} avg_batch={:.1}",
            stats.committed,
            stats.batches,
            stats.waits,
            elapsed.as_secs_f64(),
            stats.committed as f64 / elapsed.as_secs_f64(),
            stats.committed as f64 / stats.batches.max(1) as f64,
        );
    }
}

#[test]
fn batched_retries_share_receipts_and_publish_progress_once_before_broadcast() {
    use super::{WriteEntry, commit_batch};
    use std::sync::{Arc, Mutex};

    let bus = EventBus::new(Default::default()).unwrap();
    let mut subscriber = bus.subscribe();
    let trace = Arc::new(Mutex::new(Vec::new()));
    let observed = trace.clone();
    bus.add_listener(Box::new(move |event| {
        observed.lock().unwrap().push(("notify", event.sequence));
    }));
    let issued_at = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
    let (tx, rx) = std::sync::mpsc::channel();
    let entries = [1, 1, 2, 1]
        .into_iter()
        .map(|index| {
            let recorded = trace.clone();
            let writes = bus.activity.clone();
            let reply = tx.clone();
            WriteEntry {
                traceparent: None,
                request: agent_event_journal::BatchAppend {
                    workspace: Some("/queue".into()),
                    publication_key: format!("progress:{index}"),
                    issued_at,
                    input: publication_input(index),
                },
                reply: Some(Box::new(move |result| {
                    reply.send(result.unwrap().event.sequence).unwrap();
                })),
                on_commit: Some(Box::new(move || {
                    assert_eq!(writes.in_flight(), 1);
                    recorded.lock().unwrap().push(("progress", index as u64));
                })),
                approx_bytes: 64,
            }
        })
        .collect();
    let count = commit_batch(
        entries,
        &bus.journal,
        &bus.broadcast,
        &bus.listeners,
        &bus.write_filters,
        &bus.activity,
        &bus.stats,
    );
    assert_eq!(count, 2);
    assert_eq!(bus.activity.in_flight(), 0);
    assert_eq!(bus.journal.position(), 2);
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), [1, 1, 2, 1]);
    assert_eq!(
        *trace.lock().unwrap(),
        [
            ("progress", 1),
            ("notify", 1),
            ("progress", 2),
            ("notify", 2)
        ]
    );
    assert_eq!(subscriber.try_recv().unwrap().sequence, 1);
    assert_eq!(subscriber.try_recv().unwrap().sequence, 2);
    assert!(subscriber.try_recv().is_err());
}

#[test]
fn write_filter_rejects_matching_publications_before_persist() {
    let bus = EventBus::new(Default::default()).unwrap();
    let journal_id = bus.journal().identity();
    bus.add_write_filter(std::sync::Arc::new(
        |request: &agent_event_journal::BatchAppend| {
            request.input.event_type != "noise.debug"
        },
    ));
    let filtered = bus.append_with_observer(
        None,
        "noise-1".into(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
        EventAppendInput::new("noise.debug", None, serde_json::json!({})),
        None,
    );
    assert!(matches!(filtered, Err(EventAppendError::Filtered)));
    let kept = bus
        .append_with_observer(
            None,
            "kept-1".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new("process.updated", None, serde_json::json!({"n": 1})),
            None,
        )
        .unwrap();
    assert_eq!(kept.event.id, format!("{journal_id}:1"));
    let records = bus
        .journal()
        .read(&EventView::global(None), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.event_type, "process.updated");
}

#[test]
fn panicking_write_filter_fails_open() {
    let bus = EventBus::new(Default::default()).unwrap();
    bus.add_write_filter(std::sync::Arc::new(|_| panic!("broken filter")));
    let receipt = bus.append_with_observer(
        None,
        "panic-1".into(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
        EventAppendInput::new("process.updated", None, serde_json::json!({})),
        None,
    );
    assert!(receipt.is_ok());
    assert_eq!(
        bus.journal()
            .read(&EventView::global(None), 0, 64)
            .unwrap()
            .records
            .len(),
        1
    );
}

#[test]
fn fully_filtered_batch_commits_nothing() {
    let bus = EventBus::new(Default::default()).unwrap();
    bus.add_write_filter(std::sync::Arc::new(
        |request: &agent_event_journal::BatchAppend| {
            request.input.event_type != "noise.debug"
        },
    ));
    for index in 1..=2 {
        let receipt = bus.append_with_observer(
            None,
            format!("noise-{index}").into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new("noise.debug", None, serde_json::json!({"i": index})),
            None,
        );
        assert!(matches!(receipt, Err(EventAppendError::Filtered)));
    }
    assert_eq!(
        bus.journal()
            .read(&EventView::global(None), 0, 64)
            .unwrap()
            .records
            .len(),
        0
    );
}

#[test]
fn filter_registered_after_writes_still_applies() {
    let bus = EventBus::new(Default::default()).unwrap();
    let first = bus.append_with_observer(
        None,
        "before-1".into(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
        EventAppendInput::new("noise.debug", None, serde_json::json!({})),
        None,
    );
    assert!(first.is_ok());
    bus.add_write_filter(std::sync::Arc::new(
        |request: &agent_event_journal::BatchAppend| {
            request.input.event_type != "noise.debug"
        },
    ));
    let second = bus.append_with_observer(
        None,
        "after-1".into(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
        EventAppendInput::new("noise.debug", None, serde_json::json!({})),
        None,
    );
    assert!(matches!(second, Err(EventAppendError::Filtered)));
}

#[test]
fn republishing_filtered_event_is_filtered_again() {
    let bus = EventBus::new(Default::default()).unwrap();
    bus.add_write_filter(std::sync::Arc::new(
        |request: &agent_event_journal::BatchAppend| {
            request.input.event_type != "noise.debug"
        },
    ));
    for _ in 1..=2 {
        let receipt = bus.append_with_observer(
            None,
            "retry-1".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new("noise.debug", None, serde_json::json!({})),
            None,
        );
        assert!(matches!(receipt, Err(EventAppendError::Filtered)));
    }
    assert_eq!(
        bus.journal()
            .read(&EventView::global(None), 0, 64)
            .unwrap()
            .records
            .len(),
        0
    );
}

#[test]
fn service_and_backend_trait_expose_write_filter_registration() {
    use super::super::{EventVisibility, SseEventBusService};
    let backend: std::sync::Arc<dyn SseEventBusBackend> =
        EventBus::new(Default::default()).unwrap();
    backend.add_write_filter(std::sync::Arc::new(
        |request: &agent_event_journal::BatchAppend| {
            request.input.event_type != "noise.debug"
        },
    ));
    let service = SseEventBusService::new(backend);
    service
        .register_catalog("noise.debug", EventVisibility::Process)
        .unwrap();
    let receipt = service.accept_sync(
        None,
        "svc-noise-1".into(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
        EventAppendInput::new("noise.debug", None, serde_json::json!({})),
    );
    assert!(matches!(receipt, Err(EventAppendError::Filtered)));
}

#[test]
fn write_filters_can_be_registered_from_listener_callbacks() {
    let bus = EventBus::new(Default::default()).unwrap();
    let registrar = bus.clone();
    bus.add_listener(Box::new(move |_| {
        // 写线程回调里注册过滤器:读守卫若跨过刷盘与监听器回调,同线程读→写会死锁。
        registrar.add_write_filter(std::sync::Arc::new(|_| true));
    }));
    let publisher = bus.clone();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let _ = publisher.append_with_observer(
            None,
            "listener-register-1".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new("process.updated", None, serde_json::json!({})),
            None,
        );
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_secs(10)).is_ok(),
        "在写线程回调里注册过滤器被阻塞:过滤器读守卫跨过了刷盘与监听器回调"
    );
}
