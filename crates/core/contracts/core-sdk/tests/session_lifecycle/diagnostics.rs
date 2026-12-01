//! 用真实本机服务验证普通设备可经 CLI 显式确认并安全落盘。

use super::*;
use core_bootstrap::device_credentials::TokenScope;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    process::{Output, Stdio},
};

#[tokio::test]
async fn diagnostic_cli_confirms_the_archive_and_never_overwrites_the_destination() {
    let data = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let destination = directory.path().join("本地诊断包.zip");
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("diagnostic-test-device", "local-user", "fixture")
        .unwrap();
    let token = credentials
        .issue_token(
            "diagnostic-test-device",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(120),
        )
        .unwrap();
    let service = TestService::serve(service);
    let address = service.address;
    let bearer = token.expose_secret();

    let declined = invoke(address, bearer, &destination, b"no\n").await;
    assert!(!declined.status.success());
    assert!(declined.stdout.is_empty());
    assert!(!destination.exists());
    let saved = invoke(address, bearer, &destination, b"yes\n").await;
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    let receipt: Value = serde_json::from_slice(&saved.stdout).unwrap();
    let bytes = fs::read(&destination).unwrap();
    assert_eq!(receipt["state"], "ready");
    assert_eq!(receipt["size_bytes"], bytes.len());
    assert_eq!(receipt["sha256"], format!("{:x}", Sha256::digest(&bytes)));
    assert!(receipt.get("confirmation_token").is_none());
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
    assert_eq!(zip.len(), 2);
    assert!(zip.by_name("manifest.json").is_ok());
    let mut diagnostics = String::new();
    zip.by_name("diagnostics.json")
        .unwrap()
        .read_to_string(&mut diagnostics)
        .unwrap();
    assert!(!diagnostics.contains("diagnostic-test-device"));
    let duplicate = invoke(address, bearer, &destination, b"yes\n").await;
    assert!(!duplicate.status.success());
    assert_eq!(fs::read(&destination).unwrap(), bytes);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    service.finish().await;
}

#[tokio::test]
async fn diagnostic_cli_retries_the_original_confirmation_and_preserves_a_late_collision() {
    use axum::{
        Json, Router,
        http::{StatusCode, header},
        routing::{get, post},
    };
    use serde_json::json;
    use std::{
        sync::{Arc, Mutex},
        time::{SystemTime, UNIX_EPOCH},
    };
    const ARCHIVE: &[u8] = b"PK\x03\x04diagnostic fixture";
    let output = tempfile::tempdir().unwrap();
    let target = output.path().join("collision.zip");
    let confirmed_bodies = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/api/v1/capabilities", get(|| async {Json(json!({"protocol_version":"codeagent.v1","transports":["http"],"features":[]}))}))
        .route("/api/v1/diagnostics/export", post({
            let target = target.clone();
            let confirmed_bodies = confirmed_bodies.clone();
            move |Json(body): Json<Value>| {
                let confirmed_bodies = confirmed_bodies.clone();
                let target = target.clone();
                async move {
                    let expiry = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 60;
                    if body.get("confirmation_token").is_none() {
                        return (StatusCode::ACCEPTED, Json(json!({"state":"confirmation_required",
                            "confirmation_token":"12".repeat(32),"expires_at_unix_seconds": expiry})));
                    }
                    let mut sent = confirmed_bodies.lock().unwrap();
                    sent.push(body);
                    if sent.len() == 1 {
                        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"status":503,"code":"unavailable","retryable":true})));
                    }
                    fs::write(target, b"existing user bytes").unwrap();
                    let id = "ab".repeat(32);
                    (StatusCode::ACCEPTED, Json(json!({"state":"ready","export_id":id,
                        "download_path":format!("/api/v1/diagnostics/exports/{id}"),
                        "sha256":format!("{:x}",Sha256::digest(ARCHIVE)),"size_bytes":ARCHIVE.len(),
                        "expires_at_unix_seconds":expiry})))
                }
            }
        }))
        .route("/api/v1/diagnostics/exports/{id}", get(|| async { ([(header::CONTENT_TYPE,"application/zip")], ARCHIVE) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let result = invoke(address, TOKEN, &target, b"yes\n").await;
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    let confirm = confirmed_bodies.lock().unwrap();
    assert_eq!(confirm.len(), 2);
    assert_eq!(confirm[0], confirm[1]);
    assert_eq!(confirm[0]["confirmation_token"], "12".repeat(32));
    assert_eq!(fs::read(&target).unwrap(), b"existing user bytes");
    assert_eq!(fs::read_dir(output.path()).unwrap().count(), 1);
    server.abort();
}

async fn invoke(address: SocketAddr, token: &str, path: &Path, input: &'static [u8]) -> Output {
    let token = token.to_owned();
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(["diagnostics", "export", "--output"])
            .arg(path)
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(input);
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}
