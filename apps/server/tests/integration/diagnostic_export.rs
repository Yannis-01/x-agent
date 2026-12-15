//! 验证真实本机连接上的二次确认、重放和脱敏归档。

use core_bootstrap::LocalService;
use core_bootstrap::device_credentials::TokenScope;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Read},
    net::SocketAddr,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};

const TOKEN: &str = "diagnostic-fixture-secret";
const PATH: &str = "/api/v1/diagnostics/export";
const PRIVATE_PROMPT: &str = "diagnostic-private-prompt-content";
const PRIVATE_PATH: &str = "diagnostic-private-workspace-path";
const PRIVATE_SESSION: &str = "diagnostic-private-session-id";

#[tokio::test]
async fn diagnostic_zip_requires_confirmation_is_repeatable_and_leaves_a_receipt() {
    let directory = tempfile::Builder::new()
        .prefix("diagnostic-private-dir-")
        .tempdir()
        .unwrap();
    let initial = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let address = initial.local_addr().unwrap();
    let database_path = directory.path().join("db/codeagent.sqlite");
    seed_private_session(&database_path);
    let (stop, signal) = oneshot::channel();
    let running = tokio::spawn(initial.serve_until(async {
        let _ = signal.await;
    }));
    let input = json!({"request_id":"diagnostic-fixture-request", "idempotency_key":"diagnostic-fixture-key"});
    request(address, "GET", "/health", false, None).await;
    let mut server_path = input.clone();
    server_path["path"] = PRIVATE_PATH.into();
    assert!(
        request(address, "POST", PATH, true, Some(&server_path))
            .await
            .0
            .contains(" 400 ")
    );
    let first = post(address, &input).await;
    assert_eq!(first["state"], "confirmation_required");
    assert_eq!(post(address, &input).await, first);
    let mut mismatch = input.clone();
    mismatch["request_id"] = "different-request".into();
    mismatch["confirmation_token"] = first["confirmation_token"].clone();
    assert!(
        request(address, "POST", PATH, true, Some(&mismatch))
            .await
            .0
            .contains(" 409 ")
    );
    let mut confirmed = input.clone();
    confirmed["confirmation_token"] = first["confirmation_token"].clone();
    let ready = post(address, &confirmed).await;
    assert_eq!(ready["state"], "ready");
    assert_eq!(post(address, &confirmed).await, ready);
    let download = ready["download_path"].as_str().unwrap();
    let rejected = request(address, "GET", download, false, None).await;
    assert!(rejected.0.contains(" 401 "));
    let (headers, bytes) = request(address, "GET", download, true, None).await;
    assert!(headers.contains(" 200 ") && headers.contains("cache-control: no-store"));
    assert_eq!(ready["sha256"], hex::encode(Sha256::digest(&bytes)));
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    assert_eq!(zip.len(), 2);
    let mut manifest = String::new();
    zip.by_name("manifest.json")
        .unwrap()
        .read_to_string(&mut manifest)
        .unwrap();
    let mut diagnostics = String::new();
    zip.by_name("diagnostics.json")
        .unwrap()
        .read_to_string(&mut diagnostics)
        .unwrap();
    let combined = format!("{manifest}{diagnostics}");
    for sensitive in [
        TOKEN,
        "diagnostic-fixture-key",
        "diagnostic-fixture-request",
        "diagnostic-private-dir-",
        PRIVATE_PROMPT,
        PRIVATE_PATH,
        PRIVATE_SESSION,
    ] {
        assert!(!combined.contains(sensitive));
    }
    let data: Value = serde_json::from_str(&diagnostics).unwrap();
    let index: Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(
        index["files"],
        json!([{
            "name": "diagnostics.json", "size_bytes": diagnostics.len(),
            "sha256": hex::encode(Sha256::digest(diagnostics.as_bytes())),
        }])
    );
    assert!(data["storage"]["migration_version"].as_u64().unwrap() > 0);
    assert!(data["storage"]["schema_version"].as_u64().unwrap() > 0);
    assert_eq!(data["profile"]["name"], "default");
    assert_eq!(data["recovery"]["startup_scan"]["issue_count"], 0);
    assert!(data["metrics"]["http_completed"].as_u64().unwrap() > 0);
    let database = rusqlite::Connection::open(&database_path).unwrap();
    let (count, detail, command): (u64, String, String) = database
        .query_row(
            "SELECT COUNT(*), MIN(details_digest), MIN(request_id) FROM audit_records
         WHERE action='diagnostics.export' AND decision='exported' AND subject_id='local-user'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (count, detail.as_str()),
        (1, ready["sha256"].as_str().unwrap())
    );
    assert_eq!(command.len(), 64);
    assert!(command.bytes().all(|byte| byte.is_ascii_hexdigit()));
    drop(database);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let restarted = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let address = restarted.local_addr().unwrap();
    let (stop, signal) = oneshot::channel();
    let running = tokio::spawn(restarted.serve_until(async {
        let _ = signal.await;
    }));
    assert!(
        request(address, "POST", PATH, true, Some(&input))
            .await
            .0
            .contains(" 409 ")
    );
    assert!(
        request(address, "GET", download, true, None)
            .await
            .0
            .contains(" 404 ")
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn browser_diagnostics_requires_csrf_and_stays_with_its_device() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let origin = format!("http://{address}");
    let credentials = service.device_credentials().unwrap();
    let ttl = Duration::from_secs(120);
    for id in ["diagnostic-browser", "diagnostic-desktop"] {
        credentials
            .register_device(id, "local-user", "keychain://diagnostic-fixture")
            .unwrap();
    }
    let rw = [TokenScope::Read, TokenScope::Write];
    let bootstrap = credentials
        .issue_token(
            "diagnostic-browser",
            &[TokenScope::Read, TokenScope::Write, TokenScope::Bootstrap],
            ttl,
        )
        .unwrap();
    let nonce = credentials
        .issue_browser_nonce(
            bootstrap.expose_secret(),
            &origin,
            &rw,
            Duration::from_secs(60),
        )
        .unwrap()
        .unwrap();
    let desktop = credentials
        .issue_token("diagnostic-desktop", &rw, ttl)
        .unwrap();
    let (stop, signal) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = signal.await;
    }));

    let header_origin = format!("Origin: {origin}\r\n");
    let redeem = json!({"device_id": nonce.device_id, "nonce": nonce.expose_secret()});
    let (status, bytes) = request_with_headers(
        address,
        "POST",
        "/api/v1/auth/browser/redeem",
        &header_origin,
        Some(&redeem),
    )
    .await;
    assert!(status.contains(" 200 "), "{status}");
    let issued: Value = serde_json::from_slice(&bytes).unwrap();
    let browser = format!(
        "{header_origin}Authorization: Bearer {}\r\n",
        issued["token"].as_str().unwrap()
    );
    let browser_write = format!(
        "{browser}X-CodeAgent-CSRF: {}\r\n",
        issued["csrf_token"].as_str().unwrap()
    );
    let desktop = format!("Authorization: Bearer {}\r\n", desktop.expose_secret());
    let input =
        json!({"request_id":"browser-diagnostic-r", "idempotency_key":"browser-diagnostic-k"});
    assert!(
        request_with_headers(address, "POST", PATH, &browser, Some(&input))
            .await
            .0
            .contains(" 403 ")
    );
    let (status, bytes) =
        request_with_headers(address, "POST", PATH, &browser_write, Some(&input)).await;
    assert!(status.contains(" 202 "), "{status}");
    let preview: Value = serde_json::from_slice(&bytes).unwrap();
    let mut confirmed = input;
    confirmed["confirmation_token"] = preview["confirmation_token"].clone();
    assert!(
        request_with_headers(address, "POST", PATH, &desktop, Some(&confirmed))
            .await
            .0
            .contains(" 409 ")
    );
    let (status, bytes) =
        request_with_headers(address, "POST", PATH, &browser_write, Some(&confirmed)).await;
    assert!(status.contains(" 202 "), "{status}");
    let ready: Value = serde_json::from_slice(&bytes).unwrap();
    let download = ready["download_path"].as_str().unwrap();
    assert!(
        request_with_headers(address, "GET", download, &desktop, None)
            .await
            .0
            .contains(" 404 ")
    );
    assert!(
        request_with_headers(address, "GET", download, &browser, None)
            .await
            .0
            .contains(" 200 ")
    );
    let (_, bytes) =
        request_with_headers(address, "GET", "/api/v1/capabilities", &browser, None).await;
    let capabilities: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        capabilities["features"]
            .as_array()
            .unwrap()
            .contains(&json!("diagnostics_export"))
    );

    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

fn seed_private_session(database_path: &std::path::Path) {
    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open(database_path).unwrap();
    let at = "2026-11-22T00:00:00Z";
    store
        .create_workspace(
            "diagnostic-workspace",
            "local-user",
            PRIVATE_PATH,
            "profile",
            at,
        )
        .unwrap();
    store
        .create_session(PRIVATE_SESSION, "diagnostic-workspace", "profile", at, at)
        .unwrap();
    store
        .create_branch(
            "diagnostic-branch",
            PRIVATE_SESSION,
            None,
            "",
            "profile",
            "{}",
            at,
        )
        .unwrap();
    store
        .create_message(
            "diagnostic-message",
            PRIVATE_SESSION,
            "diagnostic-branch",
            None,
            "user",
            Some(PRIVATE_PROMPT),
            "digest",
            at,
        )
        .unwrap();
}

async fn post(address: SocketAddr, body: &Value) -> Value {
    let (headers, bytes) = request(address, "POST", PATH, true, Some(body)).await;
    assert!(
        headers.contains(" 202 "),
        "{headers} {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    authorized: bool,
    body: Option<&Value>,
) -> (String, Vec<u8>) {
    let bearer = if authorized {
        format!("Authorization: Bearer {TOKEN}\r\n")
    } else {
        String::new()
    };
    request_with_headers(address, method, path, &bearer, body).await
}

async fn request_with_headers(
    address: SocketAddr,
    method: &str,
    path: &str,
    bearer: &str,
    body: Option<&Value>,
) -> (String, Vec<u8>) {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let body = body.map(Value::to_string).unwrap_or_default();
    let wire = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{bearer}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(wire.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    timeout(Duration::from_secs(15), socket.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    let start = response
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .unwrap();
    (
        String::from_utf8(response[..start].to_vec()).unwrap(),
        response[start + 4..].to_vec(),
    )
}
