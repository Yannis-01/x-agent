//! 验证同一 WAL 代的恢复顺序，以及已发布尾片缺失时的独立基线回退。

use super::*;
use codeagent_plugin_session_management::storage::{
    EventRecord, SnapshotTrigger, WalCaptureRecord,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::{Instant, UNIX_EPOCH},
};

const SESSION: &str = "missing-wal";
const SCHEMA: &str = "v1";

#[tokio::test]
async fn missing_published_tail_recovers_the_independent_base_and_reports_loss() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let (primary, generation, record, events) = published_archive(data);
    let manifest = generation.join("manifest.json");
    let archive = generation.join("archive.json");
    let [prefix, tail] = record.archive.segments.as_slice() else {
        panic!("演练需要连续的两段真实 WAL");
    };
    let prefix_path = generation.join(format!("{}.wal", prefix.sha256));
    let tail_path = generation.join(format!("{}.wal", tail.sha256));
    let tail_bytes = fs::read(&tail_path).unwrap();
    assert_eq!(digest(&tail_bytes), tail.sha256);
    assert_eq!(digest(&fs::read(&prefix_path).unwrap()), prefix.sha256);
    let before = fs::read(&archive).unwrap();
    let original_manifest = fs::read(&manifest).unwrap();
    let damaged = b"fixture primary unavailable for WAL fallback";
    fs::write(&primary, damaged).unwrap();

    // 同一有效归档仍应先于其基线恢复，即使复制后的基线文件时间较新。
    read_maintenance(data, &events, &record.replayed.sha256).await;

    // 只移除夹具中已经发布且验证的一段，保留清单、首段与主库现场。
    assert_eq!(fs::read(&archive).unwrap(), before);
    fs::remove_file(&tail_path).unwrap();
    let (recovery_ms, snapshot_sequence) =
        read_maintenance(data, &events[..1], &record.base.sha256).await;
    assert!(!tail_path.exists());
    assert_eq!(fs::read(&archive).unwrap(), before);
    assert_eq!(fs::read(&manifest).unwrap(), original_manifest);
    assert_eq!(digest(&fs::read(&prefix_path).unwrap()), prefix.sha256);
    assert_eq!(
        digest(&fs::read(generation.join("database.sqlite")).unwrap()),
        record.base.sha256
    );
    assert_eq!(fs::read(&primary).unwrap(), damaged);

    if let Some(path) = std::env::var_os("CODEAGENT_MISSING_WAL_RECOVERY_EVIDENCE") {
        let evidence = json!({
            "format_version": 1,
            "scenario": "missing_published_wal_tail_and_damaged_primary",
            "platform": std::env::consts::OS,
            "read_only_recovery_rto_ms": recovery_ms,
            "committed_cursor": cursor(events.last().unwrap().sequence),
            "intact_archive_recovered_cursor": cursor(events.last().unwrap().sequence),
            "recovered_cursor": cursor(events[0].sequence),
            "snapshot_cursor": cursor(snapshot_sequence),
            "lost_committed_events": events.len() - 1,
            "archive_manifest_sha256": digest(&before),
            "retained_segment_sha256": prefix.sha256,
            "missing_segment_sha256": tail.sha256,
            "missing_segment_bytes": tail_bytes.len(),
            "recovered_image_sha256": record.base.sha256,
            "intact_archive_image_sha256": record.replayed.sha256,
            "new_turn_http_status": 503,
            "source_files_preserved": true,
        });
        fs::write(path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
}

fn published_archive(data: &Path) -> (PathBuf, PathBuf, WalCaptureRecord, Vec<EventRecord>) {
    let db = data.join("db");
    let generation = data.join("backups/continuous-wal-v1/generation-drill0");
    fs::create_dir(&db).unwrap();
    fs::create_dir_all(&generation).unwrap();
    let primary = db.join("codeagent.sqlite");
    let store = SqliteStore::open(&primary).unwrap();
    store
        .create_workspace(
            "w",
            "local-user",
            "../../crates/core/runtime/bootstrap",
            "policy",
            NOW,
        )
        .unwrap();
    store
        .create_session(SESSION, "w", "default", "2099-01-01T00:00:00Z", NOW)
        .unwrap();
    append_fact(&store, "base-fact");
    store
        .capture_snapshot(
            SESSION,
            "fixture-base",
            SCHEMA,
            SnapshotTrigger::Backup,
            NOW,
        )
        .unwrap()
        .unwrap();
    let mut wal = store
        .begin_wal_generation(&generation, SCHEMA, || false)
        .unwrap();
    append_fact(&store, "first-wal-fact");
    wal.capture(&store, SCHEMA, || false).unwrap().unwrap();
    append_fact(&store, "last-wal-fact");
    let mut record = wal.capture(&store, SCHEMA, || false).unwrap().unwrap();
    let events = store.read_events(SESSION, 0, 10).unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(record.base.sessions[0].last_event_sequence, Some(1));
    assert_eq!(record.replayed.sessions[0].last_event_sequence, Some(3));

    // 统一清单的日期与毫秒边界，消除机器速度对同一秒发布时间排序的影响。
    let base_millis = record.base.completed_at_unix_seconds * 1_000;
    record.captured_at_unix_millis = base_millis + 100;
    fs::write(
        generation.join("archive.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(generation.join("manifest.json"))
        .unwrap()
        .set_times(
            fs::FileTimes::new()
                .set_modified(UNIX_EPOCH + Duration::from_millis(base_millis + 900)),
        )
        .unwrap();
    (primary, generation, record, events)
}

fn append_fact(store: &SqliteStore, id: &str) {
    let payload = json!({"fixture": id}).to_string();
    store
        .append_event(
            id,
            SESSION,
            None,
            "message.saved",
            1,
            Some(&payload),
            &digest(payload.as_bytes()),
            None,
            NOW,
        )
        .unwrap();
}

async fn read_maintenance(
    data: &Path,
    expected: &[EventRecord],
    image_digest: &str,
) -> (u128, i64) {
    let started = Instant::now();
    let maintenance = timeout(
        Duration::from_secs(30),
        LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN),
    )
    .await
    .unwrap()
    .unwrap();
    let addr = maintenance.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(maintenance.serve_until(async {
        let _ = stopping.await;
    }));
    let snapshot = json_body(
        &request(
            addr,
            "GET",
            &format!("/api/v1/sessions/{SESSION}/snapshot"),
            "",
        )
        .await,
    );
    let sequence = snapshot["last_sequence"].as_i64().unwrap();
    assert_eq!(snapshot["snapshot_id"], "fixture-base");
    assert_eq!(sequence, 1);
    let replay = events_after(addr, sequence).await;
    let elapsed = started.elapsed().as_millis();
    let all = events_after(addr, 0).await;
    assert_eq!(all.len(), expected.len(), "恢复必须选择最新可验证的点");
    assert_eq!(replay, all[usize::try_from(sequence).unwrap()..]);
    for (event, expected) in all.iter().zip(expected) {
        assert_eq!(event["cursor"], cursor(expected.sequence));
        assert_eq!(event["event_id"], expected.event_id);
        assert_eq!(event["event_type"], expected.event_type);
        assert_eq!(event["event_version"], expected.event_version);
        assert_eq!(
            event["payload_json"],
            expected.payload_json.as_deref().unwrap()
        );
        assert_eq!(event["payload_digest"], expected.payload_digest);
    }
    let backup = json_body(
        &request(
            addr,
            "GET",
            &format!("/api/v1/sessions/{SESSION}/backup"),
            "",
        )
        .await,
    );
    assert_eq!(
        backup["recoverable_cursor"],
        cursor(expected.last().unwrap().sequence)
    );
    assert_eq!(backup["current_cursor"], Value::Null);
    assert_eq!(backup["possible_event_loss_window"], Value::Null);
    let refused = request(addr, "POST", &format!("/api/v1/sessions/{SESSION}/turns"), r#"{"request_id":"r","idempotency_key":"k","input":"must not run","client_capabilities":[]}"#).await;
    assert!(refused.starts_with("HTTP/1.1 503"));
    assert_eq!(events_after(addr, 0).await, all);
    let image = data
        .join("db/maintenance")
        .join(format!("{image_digest}.sqlite"));
    assert_eq!(digest(&fs::read(image).unwrap()), image_digest);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    (elapsed, sequence)
}

async fn events_after(addr: SocketAddr, sequence: i64) -> Vec<Value> {
    let path = format!(
        "/api/v1/sessions/{SESSION}/events?cursor={}",
        cursor(sequence)
    );
    let batch = json_body(&request(addr, "GET", &path, "").await);
    assert_eq!(batch["has_more"], false);
    batch["events"].as_array().unwrap().clone()
}

fn cursor(sequence: i64) -> String {
    format!("{SESSION}:{sequence}")
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
