//! 游标错误只能返回当前已授权 Session 的可信快照。

use super::*;
use codeagent_plugin_session_management::storage::SnapshotTrigger;
use core_bootstrap::device_credentials::TokenScope;
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Error as WebSocketError;

const ALPHA: &str = "/api/v1/sessions/alpha/events";
const FOREIGN: &str = "/api/v1/sessions/foreign-secret/events";

#[tokio::test]
async fn invalid_cursor_recovers_from_the_authorized_snapshot_in_every_transport() {
    let data = cursor_fixture();
    let (service, token) = start_device_reader(data.path()).await;
    let headers = format!("Authorization: Bearer {}\r\n", token.expose_secret());
    let known_snapshot = get(service.addr, "/api/v1/sessions/alpha/snapshot", &headers).await;
    assert!(
        known_snapshot.starts_with("HTTP/1.1 200"),
        "{known_snapshot}"
    );
    let known_snapshot = http_body(&known_snapshot);
    assert_eq!(known_snapshot["snapshot_id"], "cursor-base");
    assert_eq!(known_snapshot["last_sequence"], 1);

    // 超前和外会话游标都从当前 Session 的快照恢复，不回显外会话标识。
    for cursor in ["alpha:999", "foreign-secret:1"] {
        let query = format!("?cursor={cursor}");
        for suffix in ["", "/stream"] {
            let response = get(service.addr, &format!("{ALPHA}{suffix}{query}"), &headers).await;
            assert!(response.starts_with("HTTP/1.1 400"), "{response}");
            assert_cursor_reset(&http_body(&response), &known_snapshot);
        }
        let problem = denied_upgrade(
            service.addr,
            &format!("{ALPHA}/ws{query}"),
            Some(token.expose_secret()),
            400,
        )
        .await;
        assert_cursor_reset(&problem, &known_snapshot);
    }
    let headers_with_last_event = format!("{headers}Last-Event-ID: foreign-secret:1\r\n");
    let response = get(
        service.addr,
        &format!("{ALPHA}/stream"),
        &headers_with_last_event,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    assert_cursor_reset(&http_body(&response), &known_snapshot);

    let handshake = ws_request(
        service.addr,
        &format!("{ALPHA}/ws?cursor=alpha:2"),
        Some(token.expose_secret()),
    );
    let (mut socket, _) = timeout(Duration::from_secs(5), connect_async(handshake))
        .await
        .unwrap()
        .unwrap();
    let change_cursor = json!({
        "type": "subscribe",
        "payload": {"session_id": "alpha", "request_id": "change-cursor", "cursor": "foreign-secret:1"}
    });
    socket
        .send(Message::Text(change_cursor.to_string().into()))
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                let frame: Value = serde_json::from_str(text.as_str()).unwrap();
                if frame["request_id"] == "change-cursor" {
                    break frame;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(reply["type"], "error");
    assert_cursor_reset(&reply["payload"], &known_snapshot);
    let resume_cursor = reply["payload"]["cursor"].as_str().unwrap();
    drop(socket);

    let replay = get(
        service.addr,
        &format!("{ALPHA}?cursor={resume_cursor}"),
        &headers,
    )
    .await;
    assert!(replay.starts_with("HTTP/1.1 200"), "{replay}");
    assert_eq!(http_body(&replay)["events"][0]["sequence"], 2);
    service.shutdown().await;
}

#[tokio::test]
async fn isolated_and_unauthorized_paths_omit_cursor_recovery_data() {
    let data = cursor_fixture();
    let (service, token) = start_device_reader(data.path()).await;
    let headers = format!("Authorization: Bearer {}\r\n", token.expose_secret());
    let unrelated = format!("{ALPHA}?cursor=alpha:999&limit=0");
    let response = get(service.addr, &unrelated, &headers).await;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    assert_no_reset(&http_body(&response));

    for (path, code, secret) in [
        (ALPHA, 401, None),
        (FOREIGN, 404, Some(token.expose_secret())),
    ] {
        let request_headers = secret.map(|_| headers.as_str()).unwrap_or_default();
        for suffix in ["", "/stream"] {
            let response = get(
                service.addr,
                &format!("{path}{suffix}?cursor=alpha:999"),
                request_headers,
            )
            .await;
            assert!(
                response.starts_with(&format!("HTTP/1.1 {code}")),
                "{response}"
            );
            assert_no_reset(&http_body(&response));
        }
        assert_no_reset(
            &denied_upgrade(
                service.addr,
                &format!("{path}/ws?cursor=alpha:999"),
                secret,
                code,
            )
            .await,
        );
    }

    // 先用正常位置发现真实持久事件损坏，再尝试提交无效游标。
    corrupt(data.path(), "alpha", "event_version = 7");
    let response = get(service.addr, &format!("{ALPHA}?cursor=alpha:0"), &headers).await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    for (cursor, status, code) in [
        ("alpha:0", 409, "session_recovery_required"),
        ("alpha:999", 400, "validation"),
    ] {
        for suffix in ["", "/stream"] {
            let response = get(
                service.addr,
                &format!("{ALPHA}{suffix}?cursor={cursor}"),
                &headers,
            )
            .await;
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status}")),
                "{response}"
            );
            let problem = http_body(&response);
            assert_eq!(problem["code"], code);
            assert_no_reset(&problem);
        }
        let problem = denied_upgrade(
            service.addr,
            &format!("{ALPHA}/ws?cursor={cursor}"),
            Some(token.expose_secret()),
            status,
        )
        .await;
        assert_eq!(problem["code"], code);
        assert_no_reset(&problem);
    }
    service.shutdown().await;
}

fn cursor_fixture() -> tempfile::TempDir {
    let data = fixture();
    let store = SqliteStore::open(data.path().join("db/codeagent.sqlite")).unwrap();
    store
        .capture_snapshot("alpha", "cursor-base", "v1", SnapshotTrigger::Backup, NOW)
        .unwrap();
    // 启动时已有当期完整备份，定时任务不会把测试快照推进到事件头。
    let due = store
        .local_backup_window("03:00", 30, None)
        .unwrap()
        .latest_due_date;
    let backup = data.path().join(format!("backups/daily-{due}"));
    std::fs::create_dir_all(&backup).unwrap();
    store
        .create_backup(backup.join("database.sqlite"))
        .unwrap()
        .write_json(backup.join("manifest.json"))
        .unwrap();
    let digest = format!("{:x}", Sha256::digest(b"{}"));
    store
        .append_event(
            "cursor-later",
            "alpha",
            None,
            "FixtureEvent",
            1,
            Some("{}"),
            &digest,
            None,
            NOW,
        )
        .unwrap();
    store
        .create_workspace("foreign-w", "another-user", "/foreign", "policy", NOW)
        .unwrap();
    store
        .create_session(
            "foreign-secret",
            "foreign-w",
            "foreign-config",
            RETENTION,
            NOW,
        )
        .unwrap();
    data
}

async fn start_device_reader(
    data: &Path,
) -> (Running, core_bootstrap::device_credentials::IssuedToken) {
    let service = LocalService::open(data, loopback(), TOKEN).await.unwrap();
    let manager = service.device_credentials().unwrap();
    manager
        .register_device("cursor-reader", "local-user", "fixture")
        .unwrap();
    let token = manager
        .issue_token(
            "cursor-reader",
            &[TokenScope::Read],
            Duration::from_secs(60),
        )
        .unwrap();
    drop(manager);
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let job = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    (Running { addr, stop, job }, token)
}

fn ws_request(
    addr: SocketAddr,
    path: &str,
    secret: Option<&str>,
) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
    if let Some(secret) = secret {
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {secret}").parse().unwrap());
    }
    request
}

async fn denied_upgrade(addr: SocketAddr, path: &str, secret: Option<&str>, status: u16) -> Value {
    match timeout(
        Duration::from_secs(5),
        connect_async(ws_request(addr, path, secret)),
    )
    .await
    .unwrap()
    {
        Err(WebSocketError::Http(response)) => {
            assert_eq!(response.status().as_u16(), status);
            serde_json::from_slice(response.body().as_deref().unwrap()).unwrap()
        }
        result => panic!("握手应返回 HTTP {status}: {result:?}"),
    }
}

fn http_body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn assert_cursor_reset(problem: &Value, known_snapshot: &Value) {
    assert_eq!(problem["status"], 400);
    assert_eq!(problem["code"], "validation");
    assert_eq!(problem["cursor"], "alpha:1");
    assert_eq!(&problem["snapshot"], known_snapshot);
    assert!(!problem.to_string().contains("foreign-secret"));
}

fn assert_no_reset(problem: &Value) {
    assert!(problem.get("snapshot").is_none(), "{problem}");
    assert!(problem.get("cursor").is_none(), "{problem}");
}
