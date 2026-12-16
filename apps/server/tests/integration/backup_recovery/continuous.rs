//! 验证正常服务的周期采集、停机封存及损坏主库的增量恢复。

use super::*;
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

const SESSION: &str = "wal-session";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn live_service_exports_wal_then_recovers_recent_session_after_primary_damage() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let service = LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));
    let generation = timeout(Duration::from_secs(15), wait_for_generation(data))
        .await
        .unwrap();
    let create = request(
        address,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"wal-session"}"#,
    )
    .await;
    assert!(create.starts_with("HTTP/1.1 201"), "{create}");
    for index in 1..=2 {
        let input = serde_json::json!({
            "request_id": format!("wal-request-{index}"),
            "idempotency_key": format!("wal-key-{index}"),
            "input": format!("recover {index}"),
            "client_capabilities": [],
        });
        let admitted = request(
            address,
            "POST",
            "/api/v1/sessions/wal-session/turns",
            &input.to_string(),
        )
        .await;
        assert!(admitted.starts_with("HTTP/1.1 202"), "{admitted}");
    }
    timeout(Duration::from_secs(15), async {
        loop {
            let report = json_body(
                &request(address, "GET", "/api/v1/sessions/wal-session/backup", "").await,
            );
            if let Some(position) = report["recoverable_cursor"].as_str()
                && report["current_cursor"].as_str() == Some(position)
            {
                assert_eq!(report.get("possible_event_loss_window"), Some(&Value::Null));
                assert!(generation.join("archive.json").is_file());
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let committed = events_after(address, 0).await;
    let committed_events = committed["events"].as_array().unwrap();
    assert!(committed_events.len() > 1, "夹具需要多个事实验证续订");
    let committed_cursor = committed_events.last().unwrap()["cursor"].as_str().unwrap();

    stop.send(()).unwrap();
    timeout(Duration::from_secs(15), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let primary = data.join("db/codeagent.sqlite");
    // 停机可能生成快照。以停机后的只读主库复核已提交事件头，再破坏主库。
    let committed_sequence = primary_sequence(&primary);
    assert_eq!(committed_cursor, format!("{SESSION}:{committed_sequence}"));
    let damaged = b"invalid primary after continuous capture";
    fs::write(&primary, damaged).unwrap();
    let recovery_started = Instant::now();
    let maintenance = timeout(
        Duration::from_secs(30),
        LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN),
    )
    .await
    .expect("恢复夹具启动超时")
    .unwrap();
    let address = maintenance.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(maintenance.serve_until(async {
        let _ = stopping.await;
    }));
    let snapshot =
        json_body(&request(address, "GET", "/api/v1/sessions/wal-session/snapshot", "").await);
    let snapshot_sequence = snapshot["last_sequence"].as_u64().unwrap();
    assert!(snapshot["snapshot_id"].is_string());
    let payload: Value = serde_json::from_str(snapshot["snapshot_json"].as_str().unwrap()).unwrap();
    assert_eq!(payload["session"]["session_id"], SESSION);
    assert_eq!(payload["last_sequence"], snapshot_sequence);
    let resumed = events_after(address, snapshot_sequence).await;
    let recovery_ms = recovery_started.elapsed().as_millis();
    let restored = events_after(address, 0).await;
    let restored_events = restored["events"].as_array().unwrap();
    assert_eq!(restored_events, committed_events);
    for (index, event) in restored_events.iter().enumerate() {
        assert_eq!(event["sequence"], index + 1, "领域事实序号不能缺失或重复");
    }
    let snapshot_index = usize::try_from(snapshot_sequence).unwrap();
    assert_eq!(
        resumed["events"].as_array().unwrap(),
        &restored_events[snapshot_index..]
    );
    // 最终快照可能正好覆盖事件头，使用已读的第一条事实再验证一次非空续订。
    let resumed_from_first = events_after(address, 1).await;
    assert_eq!(
        resumed_from_first["events"].as_array().unwrap(),
        &restored_events[1..]
    );
    let report =
        json_body(&request(address, "GET", "/api/v1/sessions/wal-session/backup", "").await);
    let restored_cursor = restored["next_cursor"].as_str().unwrap();
    let restored_sequence = restored_events.last().unwrap()["sequence"]
        .as_u64()
        .unwrap();
    assert_eq!(report["recoverable_cursor"], restored_cursor);
    assert_eq!(restored_cursor, committed_cursor);
    assert!(report["current_cursor"].is_null());
    let rejected = request(
        address,
        "POST",
        "/api/v1/sessions/wal-session/turns",
        r#"{"request_id":"maintenance-r","idempotency_key":"maintenance-k","input":"must not run","client_capabilities":[]}"#,
    )
    .await;
    assert!(rejected.starts_with("HTTP/1.1 503"), "{rejected}");
    assert_eq!(fs::read(primary).unwrap(), damaged);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    if let Some(path) = std::env::var_os("CODEAGENT_RECOVERY_EVIDENCE") {
        let evidence = serde_json::json!({
            "scenario": "continuous_wal_primary_damage_after_clean_shutdown",
            "platform": std::env::consts::OS,
            "read_only_recovery_rto_ms": recovery_ms,
            "committed_cursor": committed_cursor,
            "recovered_cursor": restored_cursor,
            "snapshot_cursor": format!("{SESSION}:{snapshot_sequence}"),
            "lost_committed_events": committed_sequence - restored_sequence,
        });
        fs::write(path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
}

async fn events_after(address: SocketAddr, sequence: u64) -> Value {
    let path = format!("/api/v1/sessions/{SESSION}/events?cursor={SESSION}:{sequence}");
    let batch = json_body(&request(address, "GET", &path, "").await);
    assert_eq!(batch["has_more"], false, "夹具的事实应能在一页内读取");
    batch
}

fn primary_sequence(primary: &Path) -> u64 {
    let database =
        rusqlite::Connection::open_with_flags(primary, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let sequence: i64 = database
        .query_row(
            "SELECT MAX(sequence) FROM events WHERE session_id = ?1",
            [SESSION],
            |row| row.get(0),
        )
        .unwrap();
    u64::try_from(sequence).unwrap()
}

pub(super) async fn wait_for_generation(data: &Path) -> PathBuf {
    loop {
        let directory = data.join("backups/continuous-wal-v1");
        if let Ok(entries) = fs::read_dir(directory) {
            for entry in entries.flatten() {
                let generation = entry.path();
                if generation.join("manifest.json").is_file() {
                    return generation;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
