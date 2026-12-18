use super::*;
use core_contracts::sse_event::EventAppendInput;
use agent_event_journal::{EventJournal, EventView, JournalOptions};
use cordis_rs::{InjectSpec, Listener, ListenerOptions, Runtime};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const LANES: u64 = 8;

/// 和线上总线一致：观察者在写入线程里同步落盘，然后回执。
async fn lane(runtime: &Runtime, journal: Arc<EventJournal>, index: u64) -> EventScopeBinding {
    let context = runtime.context().clone();
    let namespace = context.new_event_namespace();
    let scoped = context
        .with_event_namespace(namespace)
        .map_err(std::io::Error::other)
        .unwrap()
        .with_child_event_scope();
    let listener_scope = scoped.event_scope().clone();
    let workspace = format!("C:/bench/{index}");
    context
        .inject("bench-lane", InjectSpec::none(), move |context| {
            let listener_scope = listener_scope.clone();
            let journal = journal.clone();
            let workspace = workspace.clone();
            let namespace = namespace.clone();
            async move {
                context
                    .with_event_namespace(namespace)
                    .map_err(std::io::Error::other)?
                    .with_event_scope(listener_scope)
                    .map_err(std::io::Error::other)?
                    .on(
                        Listener::<PublicEventRequested>::observer_sync(move |_, request| {
                            let receipt = journal
                                .append(
                                    Some(workspace.clone()),
                                    request.publication_key.clone(),
                                    request.issued_at,
                                    request.input.clone(),
                                )
                                .map_err(|_| EventAppendError::Unavailable);
                            request.acknowledge(receipt);
                            Ok(())
                        })
                        .options(ListenerOptions::scoped()),
                    )
                    .map_err(std::io::Error::other)?;
                Ok::<(), std::io::Error>(())
            }
        })
        .await
        .unwrap()
        .ready()
        .await
        .unwrap();
    EventScopeBinding::new(
        scoped,
        namespace,
        EventOrigin {
            workspace: Some(format!("C:/bench/{index}")),
            ..Default::default()
        },
    )
}

async fn run(label: &str, total: u64, in_flight: usize, payload_bytes: usize) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let directory = std::env::temp_dir().join(format!("sse-bench-{}-{label}", std::process::id()));
    let journal = Arc::new(EventJournal::open(JournalOptions::new(directory.clone())).unwrap());
    let mut lanes = Vec::new();
    for index in 0..LANES {
        lanes.push(lane(&runtime, journal.clone(), index).await);
    }
    let text = "x".repeat(payload_bytes);
    let ok = Arc::new(AtomicU64::new(0));
    let busy = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicU64::new(0));
    let waits = Arc::new(std::sync::Mutex::new(Vec::with_capacity(total as usize)));

    let started = Instant::now();
    let mut next = 0u64;
    let mut active: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    while next < total || !active.is_empty() {
        while next < total && active.len() < in_flight {
            let index = next;
            next += 1;
            let binding = lanes[(index % LANES) as usize].clone();
            let text = text.clone();
            let waits = Arc::clone(&waits);
            let ok = Arc::clone(&ok);
            let busy = Arc::clone(&busy);
            let failed = Arc::clone(&failed);
            active.push(tokio::spawn(async move {
                let sent = Instant::now();
                let payload = serde_json::json!({ "index": index, "text": text });
                let result = binding
                    .publish_input(
                        format!("bench:{index}"),
                        index as i64,
                        EventAppendInput::new(
                            "bench.event",
                            binding.origin().session.clone(),
                            payload,
                        ),
                    )
                    .await;
                waits.lock().unwrap().push(sent.elapsed().as_millis());
                match result {
                    Ok(_) => ok.fetch_add(1, Ordering::Relaxed),
                    Err(EventAppendError::Busy) => busy.fetch_add(1, Ordering::Relaxed),
                    Err(_) => failed.fetch_add(1, Ordering::Relaxed),
                };
            }));
        }
        tokio::time::sleep(Duration::from_micros(100)).await;
        let mut index = 0;
        while index < active.len() {
            if active[index].is_finished() {
                active.swap_remove(index).await.unwrap();
            } else {
                index += 1;
            }
        }
    }
    let elapsed = started.elapsed();

    let mut waits = Arc::try_unwrap(waits).unwrap().into_inner().unwrap();
    waits.sort_unstable();
    let percentile = |fraction: usize| {
        waits
            .get(waits.len() * fraction / 100)
            .copied()
            .unwrap_or(0)
    };

    let mut records = Vec::new();
    let mut cursor = 0u64;
    while records.len() < journal.position() as usize {
        let page = journal
            .read(&EventView::global(None), cursor, 4096)
            .unwrap();
        if page.records.is_empty() {
            break;
        }
        cursor = page.records.last().unwrap().event.sequence;
        records.extend(page.records);
    }
    let mut last = vec![u64::MAX; LANES as usize];
    let mut order_kept = true;
    for record in &records {
        let index = record.event.payload["index"].as_u64().unwrap_or_default();
        let lane = (index % LANES) as usize;
        if last[lane] != u64::MAX && index < last[lane] {
            order_kept = false;
        }
        last[lane] = index;
    }

    println!(
        "BENCH {label}: total={total} in_flight={in_flight} payload={payload_bytes}B ok={} busy={} failed={} written={} seconds={:.2} per_second={:.0} wait_ms median={} p99={} max={} order_kept={order_kept}",
        ok.load(Ordering::Relaxed),
        busy.load(Ordering::Relaxed),
        failed.load(Ordering::Relaxed),
        records.len(),
        elapsed.as_secs_f64(),
        records.len() as f64 / elapsed.as_secs_f64(),
        percentile(50),
        percentile(99),
        waits.last().copied().unwrap_or(0),
    );
    let _ = std::fs::remove_dir_all(&directory);
}

/// 写入吞吐压测。默认不运行，执行方式：
/// `cargo test -p core-runtime-services --lib --release -- --ignored bench_write_throughput --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn bench_write_throughput() {
    run("low", 20_000, 4, 64).await;
    run("medium", 20_000, 128, 64).await;
    run("high", 20_000, 1_024, 64).await;
    run("large_payload", 5_000, 128, 4_096).await;
}
