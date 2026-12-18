//! Exercise the public plugin with real local OTLP receivers and an unclean
//! writer process exit. No external exporter or operator credentials.
use super::*;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use rusqlite::{Connection, OpenFlags};
use std::{path::Path, process::Command};

fn inspect(dir: &Path) -> Connection {
    Connection::open_with_flags(dir.join("queue.db"), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn remaining(dir: &Path) -> usize {
    inspect(dir)
        .query_row("SELECT count(*) FROM outbox", [], |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn crash_recovers_two_sessions_without_new_events() {
    // Exit the test subprocess without dropping the plugin or SQLite connection.
    const CHILD: &str = "OTEL_RECOVERY_TEST_CHILD_DIR";
    if let Some(path) = std::env::var_os(CHILD) {
        let dir = Path::new(&path);
        let addr = std::env::var("OTEL_RECOVERY_TEST_LOCAL")
            .unwrap()
            .parse()
            .unwrap();
        let (host, _activation) = mount_at(addr, true, Some(dir)).await;
        let ctx = host.context();
        for session in ["a", "b"] {
            let run = Run::untagged(&ctx, session, "same-run");
            run.start_reply(1);
        }
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if dir.join("queue.db").is_file()
                    && inspect(dir)
                        .query_row("SELECT count(*) FROM open_spans", [], |r| {
                            r.get::<_, usize>(0)
                        })
                        .ok()
                        == Some(4)
                {
                    std::process::exit(73);
                }
            }
        })
        .await
        .unwrap();
        unreachable!();
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("state");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "recovery::crash_recovers_two_sessions_without_new_events",
            "--nocapture",
        ])
        .env(CHILD, &dir)
        .env("OTEL_RECOVERY_TEST_LOCAL", addr.to_string())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    assert!(dir.join("queue.db-wal").is_file());
    let original: HashSet<(Vec<u8>, Vec<u8>)> = inspect(&dir)
        .prepare("SELECT trace,span FROM open_spans")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(original.len(), 4);
    let (_host, active) = mount_at(addr, true, Some(&dir)).await;
    let mut bodies = std::collections::HashMap::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        for _ in 0..2 {
            let (path, body) = receive_body(listener.accept().await.unwrap().0).await;
            bodies.insert(path, body);
        }
    })
    .await
    .unwrap();
    active.deactivate().await.unwrap();
    let req = ExportTraceServiceRequest::decode(bodies["traces"].as_slice()).unwrap();
    let spans = &req.resource_spans[0].scope_spans[0].spans;
    assert_eq!(spans.len(), 4);
    for span in spans {
        assert!(original.contains(&(span.trace_id.clone(), span.span_id.clone())));
        result(span, "unknown", StatusCode::Unset);
        assert_eq!(text(span, "codeagent.recovery"), "unclean_exit");
    }
    for session in ["a", "b"] {
        let selected = |name: &str| {
            spans
                .iter()
                .find(|s| s.name == name && text(s, "session.id") == session)
                .unwrap()
        };
        child(selected("model.reply"), selected("agent.run"));
    }
    assert_eq!(
        spans
            .iter()
            .map(|s| &s.trace_id)
            .collect::<HashSet<_>>()
            .len(),
        2
    );
    let logs = ExportLogsServiceRequest::decode(bodies["logs"].as_slice()).unwrap();
    let records = &logs.resource_logs[0].scope_logs[0].log_records;
    assert_eq!(records.len(), 4);
    for log in records {
        assert_eq!(log.event_name, "codeagent.operation.incomplete");
        assert!(original.contains(&(log.trace_id.clone(), log.span_id.clone())));
    }
    assert_eq!(remaining(&dir), 0, "recovery must not invent metric deltas");
}

#[tokio::test]
async fn only_unconfirmed_metrics_resume_with_original_delta_and_resource() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("state");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (host, active) = mount_at(addr, true, Some(&dir)).await;
    Run::untagged(&host.context(), "user", "run").end(LoopOutcome::Completed);
    let before_failure = std::time::Instant::now();
    let server = async {
        let mut bodies = std::collections::HashMap::new();
        for _ in 0..3 {
            let stream = listener.accept().await.unwrap().0;
            let (name, bytes) =
                respond(stream, Some("Basic cGs6c2s="), None, Some("metrics")).await;
            bodies.insert(name, bytes);
        }
        bodies
    };
    let (result, first) = tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(active.deactivate(), server)
    })
    .await
    .unwrap();
    result.unwrap();
    assert_eq!(first.len(), 3);
    assert_eq!(remaining(&dir), 1);
    let retry_at: i64 = inspect(&dir)
        .query_row("SELECT retry_at FROM outbox", [], |r| r.get(0))
        .unwrap();
    assert!(retry_at > 0);
    let (_host, active) = mount_at(addr, true, Some(&dir)).await;
    let (path, body) = tokio::time::timeout(Duration::from_secs(10), async {
        receive_body(listener.accept().await.unwrap().0).await
    })
    .await
    .unwrap();
    assert!(before_failure.elapsed() >= Duration::from_secs(5));
    assert_eq!(path, "metrics");
    assert_eq!(body, first["metrics"]);
    active.deactivate().await.unwrap();
    assert_eq!(remaining(&dir), 0);
}

// Single-thread runtime: synchronous disk access here would also block the
// timer that releases the lock. A busy_timeout would lose the first batch.
#[tokio::test]
async fn callbacks_and_runtime_progress_while_another_writer_holds_the_disk() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("state");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (host, active) = mount_at(listener.local_addr().unwrap(), false, Some(&dir)).await;
    let ctx = host.context();
    let warm = Run::untagged(&ctx, "session", "warm");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            if dir.join("queue.db").is_file()
                && inspect(&dir)
                    .query_row("SELECT count(*) FROM open_spans", [], |r| {
                        r.get::<_, usize>(0)
                    })
                    .ok()
                    == Some(1)
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    let lock = Connection::open(dir.join("queue.db")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    for i in 0..512 {
        Run::untagged(&ctx, "session", &format!("run-{i}")).end(LoopOutcome::Completed);
    }
    let observed = started.elapsed();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(remaining(&dir), 0);
    lock.execute_batch("ROLLBACK").unwrap();
    warm.end(LoopOutcome::Completed);
    let spans = drain(active, listener).await;
    eprintln!("512 synchronous run start/end pairs with SQLite writer held: {observed:?}");
    assert_eq!(spans.len(), 513);
    assert_eq!(remaining(&dir), 0);
}

#[tokio::test]
async fn storage_failure_falls_back_to_live_delivery_without_overwriting_the_file() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("existing");
    std::fs::write(&path, b"leave intact").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (host, active) = mount_at(listener.local_addr().unwrap(), false, Some(&path)).await;
    Run::untagged(&host.context(), "s", "r").end(LoopOutcome::Completed);
    let spans = drain(active, listener).await;
    assert_eq!(spans.len(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), b"leave intact");
}
