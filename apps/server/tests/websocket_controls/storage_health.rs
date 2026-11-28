//! 独立连接改变 SQLite Schema 后，旧 WS 和 HTTP 共享维护门禁。

use super::*;
use core_bootstrap::{ReasonCode, ServiceState, StatusFile};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_an_index_closes_admission_without_stopping_the_listener() {
    let service = RunningService::start(false).await;
    let mut socket = service.connect("alpha").await;
    let backup_path = "/api/v1/sessions/alpha/backup";
    assert_eq!(
        local_status(service.addr, backup_path).await["current_cursor"],
        "alpha:0"
    );
    timeout(Duration::from_secs(10), async {
        while local_status(service.addr, backup_path).await["recoverable_cursor"] != "alpha:0" {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        local_status(service.addr, "/api/v1/status").await["backup_retention_days"],
        30
    );
    let database = service.directory.path().join("db/codeagent.sqlite");
    let external = rusqlite::Connection::open(database).unwrap();
    external.busy_timeout(TIMEOUT).unwrap();
    external
        .execute_batch("DROP INDEX idx_turns_session_state")
        .unwrap();
    let structure: String = external
        .pragma_query_value(None, "integrity_check", |row| row.get(0))
        .unwrap();
    assert_eq!(structure, "ok");

    let (response, body) = http_submit(service.addr, "alpha", "missing-index").await;
    assert!(response.starts_with(b"HTTP/1.1 503"), "{body}");
    let denied = command(&mut socket, &submit("alpha", "old-socket")).await;
    assert_eq!(denied["payload"]["status"], 503, "{denied}");
    assert_eq!(service.store.event_head("alpha").unwrap(), Some(0));

    let status = local_status(service.addr, "/api/v1/status").await;
    assert_eq!(status["status"], "maintenance");
    assert_eq!(status["storage_fault"], "critical_schema_missing");
    assert!(status.get("backup_retention_days").is_none(), "{status}");
    let backup = local_status(service.addr, backup_path).await;
    assert_eq!(backup["current_cursor"], Value::Null);
    assert_eq!(backup["possible_event_loss_window"], Value::Null);
    for path in ["/api/v1/recovery", "/api/v1/recovery/report"] {
        let recovery = local_request(service.addr, "GET", path, "").await;
        assert!(recovery.starts_with("HTTP/1.1 503"), "{recovery}");
        let evidence: Value =
            serde_json::from_str(recovery.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(evidence["detail"], "primary storage requires maintenance");
        assert_eq!(evidence["retryable"], false);
    }
    assert_eq!(
        local_status(service.addr, "/health").await["status"],
        "maintenance"
    );
    external
        .execute_batch(
            "CREATE INDEX idx_turns_session_state ON turns(session_id, state, updated_at)",
        )
        .unwrap();
    let (response, _) = http_submit(service.addr, "alpha", "repaired-live").await;
    assert!(response.starts_with(b"HTTP/1.1 503"));
    let file = StatusFile::new(service.directory.path());
    timeout(TIMEOUT, async {
        loop {
            if file.read().unwrap().is_some_and(|state| {
                state.state == ServiceState::Maintenance
                    && state.reason_code == ReasonCode::RuntimeStorageFault
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();

    let page = local_status(service.addr, "/api/v1/notifications").await;
    let notices = page["notifications"].as_array().unwrap();
    assert_eq!(notices.len(), 1, "{page}");
    let notice = &notices[0];
    assert_eq!(notice["category"], "maintenance");
    assert_eq!(notice["severity"], "p1");
    assert_eq!(notice["state"], "pending");
    assert_eq!(notice["title"], "主存储异常，服务进入只读维护");
    assert_eq!(
        notice["suggested_action"],
        "检查本机存储和备份，再重启服务进入恢复流程"
    );
    assert!(notice["session_id"].is_null());
    assert!(!page.to_string().contains("idx_turns_session_state"));
    let path = format!(
        "/api/v1/notifications/{}/acknowledge",
        notice["notification_id"].as_str().unwrap()
    );
    let command = json!({
        "event_id": notice["event_id"], "resource_version": notice["resource_version"],
        "request_id": "fault-confirm", "idempotency_key": "fault-confirm-key"
    });
    let browser = local_request_with_headers(
        service.addr,
        "POST",
        &path,
        &command.to_string(),
        &format!("Origin: http://{}\r\n", service.addr),
    )
    .await;
    assert!(browser.starts_with("HTTP/1.1 403"), "{browser}");
    let receipt = local_request(service.addr, "POST", &path, &command.to_string()).await;
    assert!(receipt.starts_with("HTTP/1.1 200"), "{receipt}");
    let replay = local_request(service.addr, "POST", &path, &command.to_string()).await;
    assert!(replay.starts_with("HTTP/1.1 200"), "{replay}");
    assert_eq!(
        receipt.split_once("\r\n\r\n").unwrap().1,
        replay.split_once("\r\n\r\n").unwrap().1
    );
    let page = local_status(service.addr, "/api/v1/notifications").await;
    assert_eq!(page["notifications"], json!([]));
    assert_eq!(
        local_status(service.addr, "/health").await["status"],
        "maintenance"
    );

    // 验证归属与读取事件明细是不同的依赖。主库事件表丢失仍可返回独立备份证据。
    external
        .execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE events")
        .unwrap();
    let backup = local_status(service.addr, backup_path).await;
    assert_eq!(backup["recoverable_cursor"], "alpha:0");
    assert_eq!(backup["current_cursor"], Value::Null);

    drop((external, socket));
    let response = local_request(
        service.addr,
        "POST",
        "/api/v1/status/stop",
        r#"{"confirm":true}"#,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"));
    timeout(TIMEOUT, service.job)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

pub(super) async fn local_status(addr: SocketAddr, path: &str) -> Value {
    let response = local_request(addr, "GET", path, "").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_notice_ledger_does_not_block_maintenance_status_or_get_overwritten() {
    let service = RunningService::start(false).await;
    let root = service.directory.path();
    let ledger = root.join("maintenance-notices.json");
    let bytes = b"damaged ledger";
    std::fs::write(&ledger, bytes).unwrap();
    let external = rusqlite::Connection::open(root.join("db/codeagent.sqlite")).unwrap();
    external.busy_timeout(TIMEOUT).unwrap();
    external
        .execute_batch("DROP INDEX idx_turns_session_state")
        .unwrap();
    let file = StatusFile::new(root);
    timeout(TIMEOUT, async {
        while !file
            .read()
            .unwrap()
            .is_some_and(|state| state.reason_code == ReasonCode::RuntimeStorageFault)
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let status = local_status(service.addr, "/api/v1/status").await;
    assert_eq!(status["status"], "maintenance");
    assert_eq!(status["storage_fault"], "critical_schema_missing");
    let response = local_request(service.addr, "GET", "/api/v1/notifications", "").await;
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    assert_eq!(std::fs::read(ledger).unwrap(), bytes);
    let response = local_request(
        service.addr,
        "POST",
        "/api/v1/status/stop",
        r#"{"confirm":true}"#,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    timeout(TIMEOUT, service.job)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

async fn local_request(addr: SocketAddr, method: &str, path: &str, body: &str) -> String {
    local_request_with_headers(addr, method, path, body, "").await
}

async fn local_request_with_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
    headers: &str,
) -> String {
    timeout(TIMEOUT, async {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TOKEN}\r\n{headers}Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len(),
        ).as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    }).await.unwrap()
}
