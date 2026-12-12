//! 从同一损坏主库恢复 FTS5、附件引用、回收任务和持久事件。

use super::BackupScheduler;
use crate::LocalService;
use codeagent_plugin_session_management::storage::{BackupManifest, SqliteStore, WalCaptureRecord};
use rusqlite::{Connection, OpenFlags};

#[path = "recovery_drill/domain.rs"]
mod domain;
#[path = "../../../../../../../../apps/server/tests/support/recovery_http.rs"]
mod http;

use domain::{assert_fixture, populate_domain_data, project};
use http::{TOKEN, json_body, request};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{sync::oneshot, time::timeout};

const SESSION: &str = "drill-data";
const OTHER: &str = "drill-shared";
const KEEP: (&str, &[u8]) = ("drill-shared-file", b"shared attachment fixture");
const COLLECT: (&str, &[u8]) = ("drill-unlinked-file", b"unlinked attachment fixture");
const ELIGIBLE: &str = "2099-01-01T00:00:00Z";
const DATABASE: &str = "db/codeagent.sqlite";
const LIMIT: Duration = Duration::from_secs(15);
const NOW: &str = "2026-11-22T00:00:00Z";

#[tokio::test]
#[ignore = "v1 持久 Turn 已删除；mock 不执行 Turn，原用例等待 V2 宿主接入"]
async fn recovery_drill_replays_fts5_attachments_gc_and_events_from_one_damaged_primary() {
    let fixture = tempfile::tempdir().unwrap();
    let data = fixture.path();
    let live = start(data).await;
    let (generation, baseline_manifest) =
        wait_for_empty_backups(data, live.address, live.backup.as_ref().unwrap()).await;
    let baseline = read_only(&generation.join("database.sqlite"));
    assert_eq!(count(&baseline, "SELECT COUNT(*) FROM memory_documents"), 0);
    assert_eq!(count(&baseline, "SELECT COUNT(*) FROM attachments"), 0);
    drop(baseline);

    for session in [SESSION, OTHER] {
        let response = request(
            live.address,
            "POST",
            "/api/v1/sessions",
            &serde_json::json!({"session_id":session}).to_string(),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 201"), "{response}");
    }
    // 领域夹具和真实 HTTP 使用同一个写入器，全部进入已经建立的 WAL 代。
    let files = populate_domain_data(&live.store, data);
    // 两次真实 HTTP 接纳写入领域事件。这里没有模型调度器，恢复只能读出原证据。
    for index in 1..=2 {
        let response = request(
            live.address,
            "POST",
            "/api/v1/sessions/drill-data/turns",
            &serde_json::json!({
                "request_id":format!("drill-{index}"),"idempotency_key":format!("drill-{index}"),
                "input":format!("recovery fixture {index}"),"client_capabilities":[],
            })
            .to_string(),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    }
    let before = facts(live.address, 0).await;
    let cursor = sequence(&before);
    assert!(cursor > 1);
    live.stop().await;

    let primary = data.join(DATABASE);
    let original = read_only(&primary);
    let expected = project(&original);
    assert_fixture(&expected);
    assert_eq!(
        sequence(&before),
        count(
            &original,
            "SELECT COUNT(*) FROM events WHERE session_id='drill-data'"
        )
    );
    drop(original);
    let archived: WalCaptureRecord =
        serde_json::from_slice(&fs::read(generation.join("archive.json")).unwrap()).unwrap();
    assert_eq!(archived.base, baseline_manifest);
    assert!(!generation.join("coverage-gap.json").exists());
    assert!(!archived.archive.segments.is_empty());
    assert_ne!(
        archived.archive.final_image_sha256,
        archived.archive.base_sha256
    );

    // 保留被损坏的主库和诊断侧车，真实启动器只能发布独立的只读副本。
    let damaged = b"recovery drill: damaged primary";
    fs::write(&primary, damaged).unwrap();
    let wal = data.join("db/codeagent.sqlite-wal");
    let shm = data.join("db/codeagent.sqlite-shm");
    fs::write(&wal, b"diagnostic WAL fixture").unwrap();
    fs::write(&shm, b"diagnostic SHM fixture").unwrap();
    let recovered = start(data).await;
    let status = json_body(&request(recovered.address, "GET", "/api/v1/status", "").await);
    assert_eq!(status["status"], "maintenance");
    let image = data
        .join("db/maintenance")
        .join(format!("{}.sqlite", archived.archive.final_image_sha256));
    let restored = read_only(&image);
    assert_eq!(
        hash(&fs::read(&image).unwrap()),
        archived.archive.final_image_sha256
    );
    let recovered_projection = project(&restored);
    assert_eq!(recovered_projection, expected);
    assert!(
        restored
            .execute("DELETE FROM attachment_gc_jobs", [])
            .is_err()
    );
    drop(restored);

    let after = facts(recovered.address, 0).await;
    assert_eq!(after, before, "回放应保留原事件标识、摘要、正文和顺序");
    let snapshot = json_body(
        &request(
            recovered.address,
            "GET",
            "/api/v1/sessions/drill-data/snapshot",
            "",
        )
        .await,
    );
    let snapshot_head = snapshot["last_sequence"].as_u64().unwrap();
    assert!(snapshot["snapshot_id"].is_string());
    assert_eq!(snapshot_head, cursor);
    for start in [snapshot_head, 1] {
        let resumed = facts(recovered.address, start).await;
        assert_eq!(resumed, after[start as usize..]);
    }
    let read_only_response = request(
        recovered.address,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"must-not-write"}"#,
    )
    .await;
    assert!(
        read_only_response.starts_with("HTTP/1.1 503"),
        "{read_only_response}"
    );
    recovered.stop().await;
    assert_eq!(fs::read(primary).unwrap(), damaged);
    assert_eq!(fs::read(wal).unwrap(), b"diagnostic WAL fixture");
    assert_eq!(fs::read(shm).unwrap(), b"diagnostic SHM fixture");
    for (path, bytes) in files {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    if let Some(path) = std::env::var_os("CODEAGENT_RECOVERY_DATA_EVIDENCE") {
        let evidence = serde_json::json!({
            "scenario":"continuous_wal_recovery_domain_consistency",
            "platform":std::env::consts::OS,
            "wal_segment_count":archived.archive.segments.len(),
            "recovered_image_sha256":archived.archive.final_image_sha256,
            "committed_cursor":format!("{SESSION}:{cursor}"),
            "recovered_cursor":format!("{SESSION}:{}", sequence(&after)),
            "snapshot_cursor":format!("{SESSION}:{snapshot_head}"),
            "lost_committed_events":cursor - sequence(&after),
            "original_files_preserved":true,
            "recovered":recovered_projection,
        });
        fs::write(path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
}

async fn wait_for_empty_backups(
    data: &Path,
    address: SocketAddr,
    backup: &BackupScheduler,
) -> (PathBuf, BackupManifest) {
    timeout(LIMIT, async {
        let root = data.join("backups/continuous-wal-v1");
        loop {
            let full = json_body(&request(address, "GET", "/api/v1/status", "").await);
            if full["last_successful_full_backup_unix_seconds"].is_number()
                && let Ok(active) = backup.wal.try_lock()
                && let Some(active) = active.generation.as_ref()
                && let Ok(entries) = fs::read_dir(&root)
                && let Some(base) = entries.flatten().map(|entry| entry.path()).find(|path| {
                    BackupManifest::read_json(path.join("manifest.json"))
                        .is_ok_and(|manifest| &manifest == active.base_manifest())
                })
            {
                // 内存代已发布，避免仅看到仍处于装配阶段的清单。
                return (base, active.base_manifest().clone());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("写入夹具前应先发布空的全量镜像和 WAL 基线")
}

struct Running {
    address: SocketAddr,
    store: SqliteStore,
    backup: Option<BackupScheduler>,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Running {
    async fn stop(self) {
        self.stop.send(()).unwrap();
        timeout(LIMIT, self.task).await.unwrap().unwrap().unwrap();
    }
}

async fn start(data: &Path) -> Running {
    let service = timeout(
        LIMIT,
        LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN),
    )
    .await
    .unwrap()
    .unwrap();
    let address = service.local_addr().unwrap();
    let store = service.state.storage.clone().unwrap();
    let backup = service.backup.clone();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));
    Running {
        address,
        store,
        backup,
        stop,
        task,
    }
}

fn read_only(path: &Path) -> Connection {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn count(database: &Connection, sql: &str) -> u64 {
    database.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sequence(events: &[Value]) -> u64 {
    events.last().unwrap()["sequence"].as_u64().unwrap()
}

async fn facts(address: SocketAddr, start: u64) -> Vec<Value> {
    let page = json_body(
        &request(
            address,
            "GET",
            &format!("/api/v1/sessions/{SESSION}/events?cursor={SESSION}:{start}"),
            "",
        )
        .await,
    );
    assert_eq!(page["has_more"], false);
    let facts = page["events"].as_array().unwrap().clone();
    for (index, value) in facts.iter().enumerate() {
        assert_eq!(value["sequence"], start + index as u64 + 1);
        assert_eq!(value["durability"], "durable");
    }
    facts
}
