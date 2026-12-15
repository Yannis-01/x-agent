//! 状态面板通过真实 HTTP 提供聚合观测，可信启动器可请求正常排空。

use core_bootstrap::{LocalService, ServiceState, StatusFile, device_credentials::TokenScope};
use std::{future::pending, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const LAUNCHER: &str = "status-stop-fixture";
const STOP: &str = "POST /api/v1/status/stop";

#[tokio::test]
async fn status_observes_live_fibers_and_persisted_global_work_without_private_fields() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let serve = tokio::spawn(service.serve_until(pending()));
    let (status, denied) = request(address, "GET /api/v1/status", None, "", "").await;
    assert_eq!(status, 401);
    assert!(!denied.contains("observations"));
    for id in ["private-session-one", "private-session-two"] {
        assert_eq!(
            request(
                address,
                "POST /api/v1/sessions",
                Some(LAUNCHER),
                "",
                &serde_json::json!({ "session_id": id }).to_string()
            )
            .await
            .0,
            201
        );
    }
    // 每个会话占用一个执行槽，同一会话的第二个 Turn 进入等待队列。
    for (id, key) in [
        ("private-session-one", "first"),
        ("private-session-two", "second"),
        ("private-session-one", "queued"),
    ] {
        let input = serde_json::json!({"request_id":key,"idempotency_key":key,
            "input":"private-turn-text","client_capabilities":[]});
        assert_eq!(
            request(
                address,
                &format!("POST /api/v1/sessions/{id}/turns"),
                Some(LAUNCHER),
                "",
                &input.to_string()
            )
            .await
            .0,
            202
        );
    }
    let (status, body) = request(address, "GET /api/v1/status", Some(LAUNCHER), "", "").await;
    assert_eq!(status, 200);
    assert!(!body.contains("private-"));
    assert!(!body.contains("codeagent.sqlite"));
    let view: serde_json::Value = serde_json::from_str(&body).unwrap();
    let observation = &view["observations"];
    assert_eq!(
        observation["cordis"],
        serde_json::json!({
            "active_fibers": 48, "pending_fibers": 0, "transitioning_fibers": 0, "unavailable_fibers": 0
        })
    );
    assert_eq!(
        observation["activity"],
        serde_json::json!({"active_turns": 2, "queued_turns": 1})
    );
    let allocated = observation["sqlite"]["allocated_bytes"].as_u64().unwrap();
    let reusable = observation["sqlite"]["reusable_bytes"].as_u64().unwrap();
    assert!(allocated > 0 && reusable <= allocated);
    assert_eq!(
        request(address, STOP, Some(LAUNCHER), "", r#"{"confirm":true}"#)
            .await
            .0,
        202
    );
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

async fn request(
    address: SocketAddr,
    request_line: &str,
    token: Option<&str>,
    origin: &str,
    body: &str,
) -> (u16, String) {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let authorization = token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let request = format!(
        "{request_line} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{authorization}{origin}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len(),
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (
        head.split_whitespace().nth(1).unwrap().parse().unwrap(),
        body.into(),
    )
}

#[tokio::test]
async fn only_the_confirmed_launcher_action_enters_graceful_shutdown() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("test-device", "local-user", "fixture")
        .unwrap();
    let device = credentials
        .issue_token(
            "test-device",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let approval = credentials
        .issue_token(
            "test-device",
            &[TokenScope::Approve],
            Duration::from_secs(60),
        )
        .unwrap();
    let serve = tokio::spawn(service.serve_until(pending()));
    for (token, can_stop) in [(device.expose_secret(), false), (LAUNCHER, true)] {
        let (status, body) = request(address, "GET /api/v1/status", Some(token), "", "").await;
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["can_stop"],
            can_stop
        );
    }
    let local_origin = format!("Origin: http://{address}\r\n");
    for (token, origin, body, expected) in [
        (None, "", r#"{"confirm":true}"#, 401),
        (
            Some(approval.expose_secret()),
            "",
            r#"{"confirm":true}"#,
            401,
        ),
        (Some(device.expose_secret()), "", r#"{"confirm":true}"#, 403),
        (
            Some(LAUNCHER),
            "Origin: https://elsewhere.test\r\n",
            r#"{"confirm":true}"#,
            403,
        ),
        (Some(LAUNCHER), &local_origin, r#"{"confirm":false}"#, 400),
        (
            Some(LAUNCHER),
            &local_origin,
            r#"{"confirm":true,"extra":0}"#,
            400,
        ),
    ] {
        assert_eq!(
            request(address, STOP, token, origin, body).await.0,
            expected
        );
    }
    assert_eq!(
        request(
            address,
            STOP,
            Some(LAUNCHER),
            &local_origin,
            r#"{"confirm":true}"#
        )
        .await
        .0,
        202
    );
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        StatusFile::new(directory.path())
            .read()
            .unwrap()
            .unwrap()
            .state,
        ServiceState::Stopped
    );
}

/// SDV: Maintenance management survives unavailable optional business services.
#[tokio::test]
async fn sdv_launcher_can_stop_diagnostic_maintenance() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("db/codeagent.sqlite");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(database).unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "local-user", ".", "local", now)
        .unwrap();
    store
        .create_session("s", "w", "cfg", "2027-02-20T00:00:00Z", now)
        .unwrap();
    store
        .save_snapshot("bad", "s", 0, "{}", "digest", "future", now)
        .unwrap();
    drop(store);

    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let status = StatusFile::new(directory.path());
    assert_eq!(
        status.read().unwrap().unwrap().state,
        ServiceState::Maintenance
    );
    let address = service.local_addr().unwrap();
    let serve = tokio::spawn(async move {
        let served = service.serve_until(pending()).await;
        assert!(served.is_ok(), "maintenance server failed: {served:?}");
        served
    });
    let (code, payload) = request(address, "GET /api/v1/status", Some(LAUNCHER), "", "").await;
    assert_eq!(code, 200);
    let status_view: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(status_view["status"], "maintenance");
    assert!(
        status_view["observations"]["cordis"]["active_fibers"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(
        status_view["observations"]["sqlite"]["allocated_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(status_view["observations"].get("activity").is_none());
    assert_eq!(
        request(
            address,
            "POST /api/v2/host/headless",
            Some(LAUNCHER),
            "",
            r#"{"execution_mode":"shared","prompt":"blocked"}"#
        )
        .await
        .0,
        503,
    );
    assert_eq!(
        request(address, STOP, Some(LAUNCHER), "", r#"{"confirm":true}"#)
            .await
            .0,
        202
    );
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(status.read().unwrap().unwrap().state, ServiceState::Stopped);
}
