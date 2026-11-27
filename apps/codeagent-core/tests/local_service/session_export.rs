//! 从真实 HTTP 入口验证 Session 导出的授权、确认和 ZIP 内容。

use super::*;
use core_bootstrap::device_credentials::TokenScope;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;

#[tokio::test]
async fn export_requires_authentication_and_confirmation_and_replays_the_handle() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(
        directory.path().join("db/codeagent.sqlite"),
    )
    .unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace(
            "private",
            "foreign-owner",
            "../../crates/core/runtime/bootstrap",
            "p",
            now,
        )
        .unwrap();
    store
        .create_session("foreign", "private", "p", now, now)
        .unwrap();
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("export-device", "local-user", "keychain://export")
        .unwrap();
    let device_token = devices
        .issue_token(
            "export-device",
            &[TokenScope::Read, TokenScope::Write],
            std::time::Duration::from_secs(120),
        )
        .unwrap();
    drop(devices);
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let json = "Content-Type: application/json\r\n";
    let authorized = format!("{json}Authorization: Bearer {TOKEN}\r\n");
    let device = format!(
        "{json}Authorization: Bearer {}\r\n",
        device_token.expose_secret()
    );
    assert!(
        request(
            address,
            "POST",
            "/api/v1/sessions",
            &authorized,
            r#"{"session_id":"exportable"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    let route = "/api/v1/sessions/exportable/export";
    let command = json!({"request_id":"export-r", "idempotency_key":"export-k", "state_version":0});
    assert!(
        request(address, "POST", route, json, &command.to_string())
            .await
            .starts_with("HTTP/1.1 401")
    );
    let foreign_preview = request(
        address,
        "POST",
        "/api/v1/sessions/foreign/export",
        &device,
        &command.to_string(),
    )
    .await;
    assert!(
        foreign_preview.starts_with("HTTP/1.1 404"),
        "{foreign_preview}"
    );
    assert!(
        request(
            address,
            "POST",
            "/api/v1/sessions/foreign/export",
            &authorized,
            &command.to_string()
        )
        .await
        .starts_with("HTTP/1.1 404")
    );
    assert!(
        request(
            address,
            "POST",
            route,
            &authorized,
            r#"{"request_id":"export-r","idempotency_key":"export-k","state_version":1}"#
        )
        .await
        .starts_with("HTTP/1.1 409")
    );
    let original = request(address, "POST", route, &authorized, &command.to_string()).await;
    let mut stale = command.clone();
    stale["confirmation_token"] = body(&original)["confirmation_token"].clone();
    store
        .append_event(
            "export-test-event",
            "exportable",
            None,
            "TurnAccepted",
            1,
            Some(r#"{"state":"Admitted","state_version":1,"internal_token":"never-export"}"#),
            "test-digest",
            None,
            now,
        )
        .unwrap();
    assert!(
        request(address, "POST", route, &authorized, &stale.to_string())
            .await
            .starts_with("HTTP/1.1 409")
    );
    let mut command = command;
    command["idempotency_key"] = Value::String("export-k-v2".into());
    let preview = request(address, "POST", route, &authorized, &command.to_string()).await;
    assert!(preview.starts_with("HTTP/1.1 202"), "{preview}");
    let preview = body(&preview);
    assert_eq!(preview["state"], "confirmation_required");
    assert_eq!(preview["session_id"], "exportable");
    let mut confirmed = command;
    confirmed["confirmation_token"] = Value::String("0".repeat(64));
    assert!(
        request(address, "POST", route, &authorized, &confirmed.to_string())
            .await
            .starts_with("HTTP/1.1 409")
    );
    confirmed["confirmation_token"] = preview["confirmation_token"].clone();
    let publication = request(address, "POST", route, &authorized, &confirmed.to_string()).await;
    assert!(publication.starts_with("HTTP/1.1 202"), "{publication}");
    let handle = body(&publication);
    assert_eq!(handle["session_id"], "exportable");
    let replay = request(address, "POST", route, &authorized, &confirmed.to_string()).await;
    assert_eq!(body(&replay), handle);
    let path = handle["download_path"].as_str().unwrap();
    assert!(get(address, path, "").await.starts_with("HTTP/1.1 401"));
    let foreign_path = path.replacen("/exportable/", "/foreign/", 1);
    let foreign_download = get(address, &foreign_path, &device).await;
    assert!(
        foreign_download.starts_with("HTTP/1.1 404"),
        "{foreign_download}"
    );
    let bytes = download(address, path, &device).await;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let session: Value = serde_json::from_reader(archive.by_name("session.json").unwrap()).unwrap();
    assert_eq!(session["session_id"], "exportable");
    let manifest: Value =
        serde_json::from_reader(archive.by_name("manifest.json").unwrap()).unwrap();
    assert_eq!(manifest["format_version"], 1);
    let mut events = String::new();
    archive
        .by_name("events.json")
        .unwrap()
        .read_to_string(&mut events)
        .unwrap();
    assert!(!events.contains("never-export"));
    assert!(events.contains(r#""queue_sequence":null"#));
    let entry = manifest["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == "events.json")
        .unwrap();
    assert_eq!(
        entry["sha256"],
        format!("{:x}", Sha256::digest(events.as_bytes()))
    );
    let db = rusqlite::Connection::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM audit_records WHERE action = 'session.export'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    let deletion = "/api/v1/sessions/exportable/delete";
    let mut delete_command =
        json!({"request_id":"del-r", "idempotency_key":"del-k", "state_version":0});
    let preview = request(
        address,
        "POST",
        deletion,
        &authorized,
        &delete_command.to_string(),
    )
    .await;
    delete_command["confirmation_token"] = body(&preview)["confirmation_token"].clone();
    let result = request(
        address,
        "POST",
        deletion,
        &authorized,
        &delete_command.to_string(),
    )
    .await;
    assert!(result.starts_with("HTTP/1.1 202"), "{result}");
    assert_deleted_export_revoked(address, path, &authorized).await;
    drop(db);
    drop(store);
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    let restarted = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let address = restarted.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(restarted.serve_until(async {
        let _ = stopped.await;
    }));
    assert_deleted_export_revoked(address, path, &authorized).await;
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

async fn assert_deleted_export_revoked(address: SocketAddr, path: &str, authorized: &str) {
    let recreated = request(
        address,
        "POST",
        "/api/v1/sessions",
        authorized,
        r#"{"session_id":"exportable"}"#,
    )
    .await;
    assert!(recreated.starts_with("HTTP/1.1 409"), "{recreated}");
    assert!(
        get(address, path, authorized)
            .await
            .starts_with("HTTP/1.1 404")
    );
}

fn body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test]
async fn export_rejects_a_dangling_attachment_reference() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let database = directory.path().join("db/codeagent.sqlite");
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(&database).unwrap();
    let at = "2026-11-22T00:00:00Z";
    store
        .create_workspace(
            "workspace-export",
            "local-user",
            "../../crates/core/runtime/bootstrap",
            "p",
            at,
        )
        .unwrap();
    store
        .create_session("broken-export", "workspace-export", "p", at, at)
        .unwrap();
    let raw = rusqlite::Connection::open(&database).unwrap();
    // 模拟历史库在未启用外键时留下的引用，正常写入口不能创建此状态。
    raw.pragma_update(None, "foreign_keys", false).unwrap();
    raw.execute(
        "INSERT INTO attachment_references(attachment_id,session_id,reference_kind,created_at)
         VALUES ('missing-attachment','broken-export','message',?1)",
        [at],
    )
    .unwrap();

    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Content-Type: application/json\r\nAuthorization: Bearer {TOKEN}\r\n");
    let response = request(
        address,
        "POST",
        "/api/v1/sessions/broken-export/export",
        &authorized,
        r#"{"request_id":"broken-r","idempotency_key":"broken-k","state_version":0}"#,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert_eq!(body(&response)["code"], "conflict");
    assert!(!response.contains("missing-attachment"));
    let audit_count: i64 = raw
        .query_row(
            "SELECT count(*) FROM audit_records WHERE action='session.export'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(audit_count, 0);
    // 停机快照会独立校验所有外键，因此先撤回本例注入的历史损坏。
    raw.execute(
        "DELETE FROM attachment_references WHERE attachment_id='missing-attachment'",
        [],
    )
    .unwrap();
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn export_packages_owned_message_and_verified_attachment() {
    use codeagent_plugin_session_management::storage::{
        SqliteStore, create_private_managed_directory,
    };
    use rusqlite::types::Value as SqlValue;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("private");
    create_private_managed_directory(&root).unwrap();
    let attachments = root.join("attachments");
    create_private_managed_directory(&attachments).unwrap();
    let service = LocalService::open(&root, loopback(), TOKEN).await.unwrap();
    let address = service.local_addr().unwrap();
    let database_path = root.join("db/codeagent.sqlite");
    let store = SqliteStore::open(&database_path).unwrap();
    let at = "2026-11-22T00:00:00Z";
    store
        .create_workspace("workspace-export-owner", "local-user", "owned", "p", at)
        .unwrap();
    store
        .create_session("attachment-export", "workspace-export-owner", "c", at, at)
        .unwrap();
    store
        .create_branch(
            "attachment-export-branch",
            "attachment-export",
            None,
            "",
            "c",
            "{}",
            at,
        )
        .unwrap();
    store
        .create_message(
            "message",
            "attachment-export",
            "attachment-export-branch",
            None,
            "user",
            Some("普通文本输入"),
            "fixture",
            at,
        )
        .unwrap();
    store
        .create_message(
            "internal",
            "attachment-export",
            "attachment-export-branch",
            None,
            "system",
            Some("never-include-internal-message"),
            "fixture",
            at,
        )
        .unwrap();
    let raw = rusqlite::Connection::open(&database_path).unwrap();
    raw.execute(
        "INSERT INTO config_snapshots VALUES ('c','projection-digest','1',?1,'local-user',?2)",
        rusqlite::params![r#"{"secret":"never-include-config-secret"}"#, at],
    )
    .unwrap();
    drop(raw);
    let fixture = b"attachment fixture";
    let digest = format!("{:x}", Sha256::digest(fixture));
    let match_path = format!("attachments/{digest}");
    store
        .create_attachment(
            "fixture",
            "local-user",
            &match_path,
            &digest,
            fixture.len() as i64,
            "text/plain",
            at,
        )
        .unwrap();
    store
        .add_attachment_reference("fixture", "attachment-export", None, None, "message", at)
        .unwrap();
    let file = root.join(&match_path);
    // Match real uploads: publish a private file with an explicit user owner,
    // including when the Windows test token defaults to Administrators.
    let artifact_files =
        codeagent_plugin_session_management::storage::ArtifactDirectory::open(&root).unwrap();
    artifact_files
        .save(&digest, b"tampered content!!", || Ok(()))
        .unwrap();
    std::fs::rename(root.join("artifacts").join(format!("{digest}.txt")), &file).unwrap();

    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Content-Type: application/json\r\nAuthorization: Bearer {TOKEN}\r\n");
    let route = "/api/v1/sessions/attachment-export/export";
    let mut command =
        json!({"request_id":"attachment-r","idempotency_key":"attachment-k","state_version":0});
    let preview = request(address, "POST", route, &authorized, &command.to_string()).await;
    command["confirmation_token"] = body(&preview)["confirmation_token"].clone();
    let raw = rusqlite::Connection::open(&database_path).unwrap();
    // 旧 SQLite 表没有 STRICT 约束。预览后注入错误数值、列类型和不可编码的引用。
    let size = "UPDATE attachments SET size_bytes=?1";
    let valid_size = SqlValue::Integer(fixture.len() as i64);
    for (update, corrupt, restore) in [
        (size, SqlValue::Integer(-1), valid_size.clone()),
        (size, SqlValue::Real(1.5), valid_size.clone()),
        (size, SqlValue::Text("unknown".into()), valid_size),
        (
            "UPDATE attachments SET media_type=?1",
            SqlValue::Blob(vec![b'a']),
            SqlValue::Text("text/plain".into()),
        ),
        (
            "UPDATE attachment_references SET reference_kind=?1",
            SqlValue::Blob(vec![b'a']),
            SqlValue::Text("message".into()),
        ),
    ] {
        raw.execute(update, [&corrupt]).unwrap();
        let invalid = request(address, "POST", route, &authorized, &command.to_string()).await;
        raw.execute(update, [restore]).unwrap();
        assert!(
            invalid.starts_with("HTTP/1.1 409"),
            "{update}: {corrupt:?}: {invalid}"
        );
        assert_eq!(body(&invalid)["code"], "conflict");
    }
    drop(raw);
    assert!(
        request(address, "POST", route, &authorized, &command.to_string())
            .await
            .starts_with("HTTP/1.1 409")
    );
    std::fs::write(&file, fixture).unwrap();
    let confirmed = request(address, "POST", route, &authorized, &command.to_string()).await;
    assert!(confirmed.starts_with("HTTP/1.1 202"), "{confirmed}");
    let handle = body(&confirmed);
    let bytes = download(
        address,
        handle["download_path"].as_str().unwrap(),
        &authorized,
    )
    .await;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut actual = Vec::new();
    archive
        .by_name(&match_path)
        .unwrap()
        .read_to_end(&mut actual)
        .unwrap();
    assert_eq!(actual, fixture);
    let messages: Value =
        serde_json::from_reader(archive.by_name("messages.json").unwrap()).unwrap();
    let messages = messages.as_array().unwrap();
    assert!(
        messages
            .iter()
            .any(|message| message["content"] == "普通文本输入")
    );
    assert!(
        !messages
            .iter()
            .any(|message| message["content"] == "never-include-internal-message")
    );
    let config: Value =
        serde_json::from_reader(archive.by_name("configuration.json").unwrap()).unwrap();
    assert_eq!(config[0]["source_digest"], "projection-digest");
    assert!(!config.to_string().contains("never-include-config-secret"));
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

pub(super) async fn download(address: SocketAddr, path: &str, headers: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{headers}\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut bytes = Vec::new();
    timeout(Duration::from_secs(5), stream.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert!(bytes.starts_with(b"HTTP/1.1 200"));
    let start = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap()
        + 4;
    bytes.split_off(start)
}
