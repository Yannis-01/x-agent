//! 从同一损坏主库恢复 FTS5、附件引用、回收任务和持久事件。

use crate::LocalService;
use crate::service::backup_scheduler::BackupScheduler;
use codeagent_plugin_session_management::storage::{BackupManifest, SqliteStore, WalCaptureRecord};
use rusqlite::{Connection, OpenFlags};

#[path = "recovery_drill/domain.rs"]
mod domain;
#[path = "../../../../../../../../apps/server/tests/support/recovery_http.rs"]
mod http;

use domain::{assert_fixture, populate_domain_data, project};
use http::{TOKEN, json_body, request};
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

    let project_dir = data.join("work");
    fs::create_dir(&project_dir).unwrap();
    let directory: String =
        form_urlencoded::byte_serialize(project_dir.to_str().unwrap().as_bytes()).collect();
    let create = format!("/api/v2/session?directory={directory}");
    let v2 = json_body(
        &request(
            live.address,
            "POST",
            &create,
            r#"{"title":"Recovery drill"}"#,
        )
        .await,
    );
    let v2_id = v2["id"].as_str().unwrap();
    let detail = format!("/api/v2/session/{v2_id}");
    timeout(LIMIT, async {
        loop {
            let session = json_body(&request(live.address, "GET", &detail, "").await);
            assert_eq!(session["id"], v2_id);
            if session["title"] == "Recovery drill" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("V2 title should be projected before shutdown");

    // V2 metadata and transcripts live outside the primary SQLite WAL.
    // Seed the primary's own durable facts through its live writer.
    live.store
        .create_workspace(
            "workspace-local",
            "local-user",
            project_dir.to_str().unwrap(),
            "drill-policy",
            NOW,
        )
        .unwrap();
    for session in [SESSION, OTHER] {
        live.store
            .create_session(session, "workspace-local", "drill-config", ELIGIBLE, NOW)
            .unwrap();
    }
    let files = populate_domain_data(&live.store, data);
    for index in 1..=2 {
        let payload = serde_json::json!({"fixtureIndex":index}).to_string();
        live.store
            .append_event(
                &format!("drill-{index}"),
                SESSION,
                None,
                "message.saved",
                1,
                Some(&payload),
                &hash(payload.as_bytes()),
                None,
                NOW,
            )
            .unwrap();
    }
    let before = live.store.read_events(SESSION, 0, 10).unwrap();
    assert_eq!(
        before
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    let cursor = before.last().unwrap().sequence;
    live.stop().await;

    let metadata = data.join(".cac").join("session_meta.db");
    let title = |path: &Path| -> String {
        read_only(path)
            .query_row(
                "SELECT value FROM session_meta WHERE session_id=?1 AND name='custom_title'",
                [v2_id],
                |row| row.get(0),
            )
            .unwrap()
    };
    let persisted_title = title(&metadata);
    let primary = data.join(DATABASE);
    let original = read_only(&primary);
    let expected = project(&original);
    assert_fixture(&expected);
    assert_eq!(
        cursor as u64,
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
    let wal_bytes = preserve_sidecar(&wal, b"diagnostic WAL fixture");
    let shm_bytes = preserve_sidecar(&shm, b"diagnostic SHM fixture");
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

    let after = recovered.store.read_events(SESSION, 0, 10).unwrap();
    assert_eq!(after, before);
    let snapshot = recovered.store.latest_snapshot(SESSION).unwrap().unwrap();
    let snapshot_head = snapshot.last_sequence;
    assert!(!snapshot.snapshot_id.is_empty());
    assert_eq!(snapshot_head, cursor);
    for start in [snapshot_head, 1] {
        let resumed = recovered.store.read_events(SESSION, start, 10).unwrap();
        assert_eq!(resumed, after[start as usize..]);
    }
    let read_only_response = request(recovered.address, "POST", &create, "{}").await;
    assert!(
        read_only_response.starts_with("HTTP/1.1 503"),
        "{read_only_response}"
    );
    recovered.stop().await;
    assert_eq!(fs::read(primary).unwrap(), damaged);
    assert_eq!(fs::read(wal).unwrap(), wal_bytes);
    assert_eq!(fs::read(shm).unwrap(), shm_bytes);
    assert_eq!(title(&metadata), persisted_title);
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
            "recovered_cursor":format!("{SESSION}:{}", after.last().unwrap().sequence),
            "snapshot_cursor":format!("{SESSION}:{snapshot_head}"),
            "lost_committed_events":cursor - after.last().unwrap().sequence,
            "original_files_preserved":true,
            "v2_session_created":v2_id,
            "separate_v2_title_preserved":true,
            "restored_event_source":"sqlite_fixture",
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

fn preserve_sidecar(path: &Path, fixture: &[u8]) -> Vec<u8> {
    // Windows will not truncate a mapped SQLite SHM file. Keep its actual contents.
    match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::write(path, fixture).unwrap();
            fixture.to_vec()
        }
        Err(error) => panic!("could not read SQLite sidecar: {error}"),
    }
}
