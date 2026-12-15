use super::*;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn browser_redeems_nonce_once_and_requires_csrf_for_device_writes() {
    use core_bootstrap::device_credentials::TokenScope;
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let manager = service.device_credentials().unwrap();
    manager
        .register_device("browser", "local-user", "keychain://browser")
        .unwrap();
    let launcher = manager
        .issue_token(
            "browser",
            &[TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write],
            Duration::from_secs(120),
        )
        .unwrap();
    let nonce = manager
        .issue_browser_nonce(
            launcher.expose_secret(),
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
    let path = "/api/v1/auth/browser/redeem";
    let body = serde_json::json!({"device_id": nonce.device_id, "nonce": nonce.expose_secret()})
        .to_string();
    let json = "Content-Type: application/json\r\n";
    assert!(
        request(addr, "POST", path, json, &body)
            .await
            .starts_with("HTTP/1.1 403")
    );
    let browser = format!("{json}Origin: {origin}\r\n");
    let exchange = request(addr, "POST", path, &browser, &body).await;
    assert!(exchange.starts_with("HTTP/1.1 200"));
    assert!(exchange.contains("cache-control: no-store"));
    let (_, exchange) = exchange.split_once("\r\n\r\n").unwrap();
    let view: serde_json::Value = serde_json::from_str(exchange).unwrap();
    assert!(
        request(addr, "POST", path, &browser, &body)
            .await
            .starts_with("HTTP/1.1 401")
    );
    let authorized = format!(
        "{browser}Authorization: Bearer {}\r\n",
        view["token"].as_str().unwrap()
    );
    let session = r#"{"session_id":"browser-session"}"#;
    assert!(
        request(addr, "POST", "/api/v1/sessions", &authorized, session)
            .await
            .starts_with("HTTP/1.1 403")
    );
    let forged = format!("{authorized}X-CodeAgent-CSRF: fake-proof\r\n");
    assert!(
        request(addr, "POST", "/api/v1/sessions", &forged, session)
            .await
            .starts_with("HTTP/1.1 403")
    );
    let protected = format!(
        "{authorized}X-CodeAgent-CSRF: {}\r\n",
        view["csrf_token"].as_str().unwrap()
    );
    assert!(
        request(addr, "POST", "/api/v1/sessions", &protected, session)
            .await
            .starts_with("HTTP/1.1 201")
    );
    let sibling = manager
        .issue_token("browser", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let logout = "/api/v1/auth/logout";
    assert!(
        get(addr, "/api/v1/status", &protected)
            .await
            .contains(r#""can_logout":true"#)
    );
    assert!(
        request(addr, "POST", logout, &authorized, "{}")
            .await
            .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(
            addr,
            "POST",
            logout,
            &protected,
            r#"{"device_id":"browser"}"#
        )
        .await
        .starts_with("HTTP/1.1 400")
    );
    assert!(
        request(addr, "POST", logout, &protected, "{}")
            .await
            .starts_with("HTTP/1.1 204")
    );
    assert!(
        get(addr, "/api/v1/status", &protected)
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(
        manager
            .authenticate(sibling.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_some()
    );
    assert!(
        manager
            .authenticate(launcher.expose_secret(), TokenScope::Bootstrap)
            .unwrap()
            .is_some()
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn device_scopes_and_session_owner_are_checked_before_http_dispatch() {
    use core_bootstrap::device_credentials::TokenScope;
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("db")).unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(
        directory.path().join("db/codeagent.sqlite"),
    )
    .unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("other-space", "other-owner", ".", "local", now)
        .unwrap();
    store
        .create_session("foreign", "other-space", "cfg", "2027-02-20T00:00:00Z", now)
        .unwrap();
    drop(store);
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let manager = service.device_credentials().unwrap();
    manager
        .register_device("desk", "local-user", "keychain://desk")
        .unwrap();
    let reader = manager
        .issue_token("desk", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let writer = manager
        .issue_token(
            "desk",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let read_headers = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
        reader.expose_secret()
    );
    let write_headers = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
        writer.expose_secret()
    );
    assert!(
        get(addr, "/api/v1/status", &read_headers)
            .await
            .starts_with("HTTP/1.1 200")
    );
    assert!(
        get(addr, "/api/v1/sessions/foreign/events", &read_headers)
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &read_headers,
            r#"{"session_id":"local"}"#
        )
        .await
        .starts_with("HTTP/1.1 401")
    );
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &write_headers,
            r#"{"session_id":"local"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    assert!(
        get(addr, "/api/v1/sessions/local/events", &read_headers)
            .await
            .starts_with("HTTP/1.1 200")
    );
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/capabilities/evaluate",
            &write_headers,
            "{}"
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    let db = rusqlite::Connection::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    db.execute("UPDATE workspaces SET owner_id = 'other-owner', root_path = 'foreign-default' WHERE workspace_id = 'workspace-local'", []).unwrap();
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &write_headers,
            r#"{"session_id":"unauthorized"}"#
        )
        .await
        .starts_with("HTTP/1.1 404")
    );
    drop(db);
    manager.revoke_device("desk").unwrap();
    assert!(
        get(addr, "/api/v1/status", &read_headers)
            .await
            .starts_with("HTTP/1.1 401")
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn revoking_device_closes_an_idle_sse_subscription() {
    use core_bootstrap::device_credentials::TokenScope;
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("subscriber", "local-user", "keychain://subscriber")
        .unwrap();
    let token = credentials
        .issue_token("subscriber", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let launcher = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &launcher,
            r#"{"session_id":"open"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(format!(
        "GET /api/v1/event?session_id=open HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
        token.expose_secret(),
    ).as_bytes()).await.unwrap();
    let mut buffer = [0; 512];
    let size = timeout(Duration::from_secs(2), stream.read(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&buffer[..size]).starts_with("HTTP/1.1 200"));
    let viewer = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
        token.expose_secret()
    );
    assert!(
        request(addr, "POST", "/api/v1/auth/logout", &viewer, "{}")
            .await
            .starts_with("HTTP/1.1 204")
    );
    let mut tail = Vec::new();
    timeout(Duration::from_secs(2), stream.read_to_end(&mut tail))
        .await
        .unwrap()
        .unwrap();
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn only_native_launcher_can_revoke_a_registered_device_and_all_of_its_credentials() {
    use core_bootstrap::device_credentials::TokenScope;
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("target", "local-user", "keychain://target")
        .unwrap();
    credentials
        .register_device("caller", "local-user", "keychain://caller")
        .unwrap();
    let target_read = credentials
        .issue_token("target", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let target_bootstrap = credentials
        .issue_token("target", &[TokenScope::Bootstrap], Duration::from_secs(60))
        .unwrap();
    let caller = credentials
        .issue_token(
            "caller",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let localhost = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let browser = format!("{localhost}Origin: http://{addr}\r\n");
    let device = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
        caller.expose_secret()
    );
    let path = "/api/v1/auth/devices/target/revoke";
    for headers in [&browser, &device] {
        assert!(
            request(addr, "POST", path, headers, r#"{"confirm":true}"#)
                .await
                .starts_with("HTTP/1.1 403")
        );
    }
    assert!(
        request(addr, "POST", path, &localhost, r#"{"confirm":false}"#)
            .await
            .starts_with("HTTP/1.1 400")
    );
    assert!(
        credentials
            .authenticate(target_read.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_some()
    );
    for _ in 0..2 {
        assert!(
            request(addr, "POST", path, &localhost, r#"{"confirm":true}"#)
                .await
                .starts_with("HTTP/1.1 204")
        );
    }
    assert!(
        credentials
            .authenticate(target_read.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_none()
    );
    assert!(
        credentials
            .authenticate(target_bootstrap.expose_secret(), TokenScope::Bootstrap)
            .unwrap()
            .is_none()
    );
    assert!(
        credentials
            .authenticate(caller.expose_secret(), TokenScope::Read)
            .unwrap()
            .is_some()
    );
    assert!(
        request(addr, "POST", "/api/v1/auth/logout", &localhost, "{}")
            .await
            .starts_with("HTTP/1.1 403")
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
