//! 从本机 HTTP 入口校验删除确认和缓存淘汰。

use super::*;

fn response_body(response: &str) -> serde_json::Value {
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap()
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn a_browser_delete_checks_csrf_and_owner_on_both_steps() {
    use core_bootstrap::device_credentials::TokenScope;
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let origin = format!("http://{address}");
    let database = codeagent_plugin_session_management::storage::SqliteStore::open(
        directory.path().join("db/codeagent.sqlite"),
    )
    .unwrap();
    let now = "2026-11-22T00:00:00Z";
    database
        .create_workspace("private", "other-owner", ".", "p", now)
        .unwrap();
    database
        .create_session("foreign", "private", "p", now, now)
        .unwrap();
    drop(database);
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("browser", "local-user", "keychain://browser")
        .unwrap();
    let bootstrap = devices
        .issue_token(
            "browser",
            &[TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let nonce = devices
        .issue_browser_nonce(
            bootstrap.expose_secret(),
            &origin,
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap()
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let json = format!("Content-Type: application/json\r\nOrigin: {origin}\r\n");
    let exchange = request(
        address,
        "POST",
        "/api/v1/auth/browser/redeem",
        &json,
        &serde_json::json!({"device_id": nonce.device_id, "nonce": nonce.expose_secret()})
            .to_string(),
    )
    .await;
    assert!(exchange.starts_with("HTTP/1.1 200"));
    let view = response_body(&exchange);
    let bearer = format!(
        "{json}Authorization: Bearer {}\r\n",
        view["token"].as_str().unwrap()
    );
    let protected = format!(
        "{bearer}X-CodeAgent-CSRF: {}\r\n",
        view["csrf_token"].as_str().unwrap()
    );
    assert!(
        request(
            address,
            "POST",
            "/api/v1/sessions",
            &protected,
            r#"{"session_id":"browser-deletion"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    let preview = r#"{"request_id":"browser-r","idempotency_key":"browser-k","state_version":0}"#;
    let own = "/api/v1/sessions/browser-deletion/delete";
    assert!(
        request(address, "POST", own, &bearer, preview)
            .await
            .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(
            address,
            "POST",
            "/api/v1/sessions/foreign/delete",
            &protected,
            preview
        )
        .await
        .starts_with("HTTP/1.1 404")
    );
    let result = request(address, "POST", own, &protected, preview).await;
    assert!(result.starts_with("HTTP/1.1 202"));
    let confirmation = serde_json::json!({
        "request_id":"browser-r", "idempotency_key":"browser-k", "state_version":0,
        "confirmation_token":response_body(&result)["confirmation_token"],
    })
    .to_string();
    assert!(
        request(address, "POST", own, &bearer, &confirmation)
            .await
            .starts_with("HTTP/1.1 403")
    );
    let deleted = request(address, "POST", own, &protected, &confirmation).await;
    assert!(deleted.starts_with("HTTP/1.1 202"));
    let replay = request(address, "POST", own, &protected, &confirmation).await;
    assert!(replay.starts_with("HTTP/1.1 202"));
    assert_eq!(response_body(&deleted), response_body(&replay));
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn confirmation_deletes_the_session_and_replays_without_exposing_stale_routes() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let json = "Content-Type: application/json\r\n";
    let authorized = format!("{json}Authorization: Bearer {TOKEN}\r\n");
    let session = r#"{"session_id":"delete-me"}"#;
    let deletion = "/api/v1/sessions/delete-me/delete";
    let preview = r#"{"request_id":"delete-r","idempotency_key":"delete-k","state_version":0}"#;
    assert!(
        request(address, "POST", "/api/v1/sessions", &authorized, session)
            .await
            .starts_with("HTTP/1.1 201")
    );
    let mut subscription = TcpStream::connect(address).await.unwrap();
    subscription.write_all(
        format!("GET /api/v1/event?session_id=delete-me HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {TOKEN}\r\nConnection: close\r\n\r\n").as_bytes(),
    ).await.unwrap();
    let mut header = [0_u8; 1024];
    let length = timeout(Duration::from_secs(2), subscription.read(&mut header))
        .await
        .unwrap()
        .unwrap();
    assert!(header[..length].starts_with(b"HTTP/1.1 200"));
    assert!(
        request(address, "POST", deletion, json, preview)
            .await
            .starts_with("HTTP/1.1 401")
    );
    let result = request(address, "POST", deletion, &authorized, preview).await;
    assert!(result.starts_with("HTTP/1.1 202"), "{result}");
    assert!(result.contains("cache-control: no-store"));
    let token = response_body(&result)["confirmation_token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(token, "f".repeat(64));
    let confirmation = |token: &str| {
        serde_json::json!({
            "request_id":"delete-r", "idempotency_key":"delete-k",
            "state_version":0, "confirmation_token":token
        })
        .to_string()
    };
    assert!(
        request(
            address,
            "POST",
            deletion,
            &authorized,
            &confirmation(&"f".repeat(64))
        )
        .await
        .starts_with("HTTP/1.1 409")
    );
    let db = rusqlite::Connection::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    db.execute("UPDATE session_delete_challenges SET expires_at=0", [])
        .unwrap();
    assert!(
        request(
            address,
            "POST",
            deletion,
            &authorized,
            &confirmation(&token)
        )
        .await
        .starts_with("HTTP/1.1 409")
    );
    let next = request(address, "POST", deletion, &authorized, preview).await;
    let view = response_body(&next);
    let token = view["confirmation_token"].as_str().unwrap();
    let result = request(address, "POST", deletion, &authorized, &confirmation(token)).await;
    assert!(result.starts_with("HTTP/1.1 202"), "{result}");
    assert_eq!(response_body(&result)["state"], "Deleted");
    let repeated = request(address, "POST", deletion, &authorized, &confirmation(token)).await;
    assert_eq!(response_body(&repeated), response_body(&result));
    let mut remaining = Vec::new();
    assert!(
        timeout(
            Duration::from_secs(3),
            subscription.read_to_end(&mut remaining)
        )
        .await
        .is_ok(),
        "删除后已打开的事件流应退出",
    );
    for path in [
        "/api/v1/sessions/delete-me",
        "/api/v1/sessions/delete-me/events",
        "/api/v1/event?session_id=delete-me",
    ] {
        assert!(
            request(address, "GET", path, &authorized, "")
                .await
                .starts_with("HTTP/1.1 404")
        );
    }
    assert!(
        request(address, "POST", "/api/v1/sessions", &authorized, session)
            .await
            .starts_with("HTTP/1.1 409")
    );
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}
