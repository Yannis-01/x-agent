//! 使用 001–026 的发行脚本构造旧镜像，验证只读维护不会应用 027。

use super::*;
use rusqlite::{Connection, OpenFlags, params};
use sha2::{Digest, Sha256, Sha384};
use std::path::Path;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn session_recovery_reads_pre_027_backup_without_applying_migrations() {
    let temp = tempfile::tempdir().unwrap();
    let legacy = temp.path().join("legacy.sqlite");
    create_legacy_database(&legacy);
    let backup = temp.path().join("backups/daily-2026-11-22");
    fs::create_dir_all(&backup).unwrap();
    let image = backup.join("database.sqlite");
    let manifest = SqliteStore::create_file_backup(&legacy, &image).unwrap();
    assert_eq!(manifest.migrations.last().unwrap().version, "026");
    manifest.write_json(backup.join("manifest.json")).unwrap();
    let old_bytes = fs::read(&image).unwrap();
    let primary = temp.path().join("db/codeagent.sqlite");
    fs::create_dir(primary.parent().unwrap()).unwrap();
    fs::write(&primary, b"fixture damaged primary").unwrap();

    let service = LocalService::open(temp.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let status = json_body(&request(addr, "GET", "/api/v1/status", "").await);
    assert_eq!(status["status"], "maintenance");
    let snapshot = json_body(&request(addr, "GET", "/api/v1/sessions/legacy/snapshot", "").await);
    assert_eq!(snapshot["snapshot_id"], "legacy-snapshot");
    assert_eq!(snapshot["last_sequence"], 1);
    assert!(snapshot.get("recovery").is_none());
    let events = json_body(
        &request(
            addr,
            "GET",
            "/api/v1/sessions/legacy/events?cursor=legacy:1",
            "",
        )
        .await,
    );
    assert_eq!(events["events"][0]["sequence"], 2);
    assert_eq!(events["next_cursor"], "legacy:2");
    let write = request(
        addr,
        "POST",
        "/api/v1/sessions/legacy/turns",
        r#"{"request_id":"r","idempotency_key":"k","input":"forbidden"}"#,
    )
    .await;
    assert!(write.starts_with("HTTP/1.1 503"), "{write}");
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let copy = temp
        .path()
        .join(format!("db/maintenance/{}.sqlite", manifest.sha256));
    assert_eq!(fs::read(&copy).unwrap(), old_bytes);
    assert_eq!(fs::read(&image).unwrap(), old_bytes);
    assert_eq!(fs::read(&primary).unwrap(), b"fixture damaged primary");
    let db = Connection::open_with_flags(copy, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let applied: i64 = db
        .query_row(
            "SELECT count(*) FROM _sqlx_migrations WHERE version >= 27",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(applied, 0);
}

fn create_legacy_database(path: &Path) {
    let mut db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE schema_migrations(version TEXT PRIMARY KEY, description TEXT NOT NULL, checksum TEXT NOT NULL, applied_at TEXT NOT NULL);
         CREATE TABLE _sqlx_migrations(version BIGINT PRIMARY KEY, description TEXT NOT NULL, installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP, success BOOLEAN NOT NULL, checksum BLOB NOT NULL, execution_time BIGINT NOT NULL);"
    ).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let mut scripts = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    scripts.sort_unstable();
    for path in scripts {
        let filename = path.file_name().unwrap().to_str().unwrap();
        let Some((version, description)) = filename
            .strip_suffix(".sql")
            .and_then(|name| name.split_once('_'))
        else {
            continue;
        };
        let number: i64 = version.parse().unwrap();
        if number > 26 {
            break;
        }
        let sql = fs::read_to_string(&path).unwrap();
        let checksum = Sha384::digest(sql.as_bytes());
        let description = description.replace('_', " ");
        let tx = db.transaction().unwrap();
        tx.execute_batch(&sql).unwrap();
        tx.execute("INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) VALUES(?1,?2,1,?3,0)", params![number, description, &checksum[..]]).unwrap();
        tx.execute(
            "INSERT INTO schema_migrations VALUES(?1,?2,?3,?4)",
            params![version, description, hex::encode(checksum), NOW],
        )
        .unwrap();
        tx.commit().unwrap();
    }
    db.execute(
        "INSERT INTO workspaces VALUES('legacy-workspace','local-user','.','policy',?1,?1)",
        [NOW],
    )
    .unwrap();
    db.execute(
        "INSERT INTO sessions(session_id,workspace_id,state,state_version,config_snapshot_id,retention_until,created_at,updated_at)
         VALUES('legacy','legacy-workspace','Active',0,'config-default','2027-02-20T00:00:00Z',?1,?1)",
        [NOW],
    ).unwrap();
    for sequence in [1, 2] {
        let payload = format!(r#"{{"sequence":{sequence}}}"#);
        let digest = hex::encode(Sha256::digest(payload.as_bytes()));
        db.execute(
            "INSERT INTO events(event_id,session_id,sequence,event_type,event_version,payload_json,payload_digest,occurred_at)
             VALUES(?1,'legacy',?2,'FixtureEvent',1,?3,?4,?5)",
            params![format!("legacy-{sequence}"), sequence, payload, digest, NOW],
        ).unwrap();
    }
    db.execute(
        "INSERT INTO snapshots(snapshot_id,session_id,last_sequence,snapshot_json,snapshot_digest,schema_version,created_at)
         VALUES('legacy-snapshot','legacy',1,'{}','legacy-digest','v1',?1)",
        [NOW],
    ).unwrap();
}
