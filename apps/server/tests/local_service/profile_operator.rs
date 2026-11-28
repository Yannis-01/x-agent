//! 托管 Profile 令牌只允许原生客户端访问精确的运维路由。

use super::*;
use core_bootstrap::device_credentials::TokenScope;
use serde_json::json;

#[tokio::test]
async fn profile_operator_is_separate_from_device_plugin_approval_and_browser_scopes() {
    const PATH: &str = "/api/v1/admin/profile";
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let creds = service.device_credentials().unwrap();
    let headers = |device, scopes: &[TokenScope]| {
        creds
            .register_device(device, "local-user", "keychain://test-profile")
            .unwrap();
        let token = creds
            .issue_token(device, scopes, Duration::from_secs(90))
            .unwrap();
        format!(
            "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
            token.expose_secret()
        )
    };
    let operator = headers("profile-operator", &[TokenScope::ProfileManage]);
    let other_operator = headers("different-profile-operator", &[TokenScope::ProfileManage]);
    let ordinary = headers("plain-client", &[TokenScope::Read, TokenScope::Write]);
    let plugins = headers("plugin-client", &[TokenScope::PluginManage]);
    let approvals = headers("approval-client", &[TokenScope::Approve]);
    let bootstrap = headers(
        "bootstrap-client",
        &[TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write],
    );
    assert!(
        creds
            .issue_token(
                "profile-operator",
                &[TokenScope::Read, TokenScope::ProfileManage],
                Duration::from_secs(90)
            )
            .is_err()
    );
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    let report = get(addr, PATH, &operator).await;
    assert!(
        report.starts_with("HTTP/1.1 200"),
        "{}",
        report.lines().next().unwrap()
    );
    let report: serde_json::Value =
        serde_json::from_str(report.split_once("\r\n\r\n").unwrap().1).unwrap();
    let mut mutation = json!({"request_id":"test-profile-r", "idempotency_key":"test-profile-k",
        "expected_revision": report["revision"], "yaml":"rate_limit:\n  token_bucket_capacity: 17\n"});
    let update = format!("{PATH}/update");
    let preview = request(addr, "POST", &update, &operator, &mutation.to_string()).await;
    assert!(preview.starts_with("HTTP/1.1 202"));
    let result: serde_json::Value =
        serde_json::from_str(preview.split_once("\r\n\r\n").unwrap().1).unwrap();
    mutation["confirmation_token"] = result["confirmation_token"].clone();
    let launcher = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let body = mutation.to_string();
    for denied in [&other_operator, &launcher] {
        assert!(
            request(addr, "POST", &update, denied, &body)
                .await
                .starts_with("HTTP/1.1 409")
        );
    }
    for _ in 0..2 {
        assert!(
            request(addr, "POST", &update, &operator, &body)
                .await
                .starts_with("HTTP/1.1 202")
        );
    }
    assert!(
        request(addr, "POST", &update, &other_operator, &body)
            .await
            .starts_with("HTTP/1.1 409")
    );
    let db = rusqlite::Connection::open(data.path().join("db/codeagent.sqlite")).unwrap();
    let actor = db.query_row("SELECT subject_id, device_id FROM audit_records WHERE action='profile.apply' AND request_id='test-profile-r'",
        [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).unwrap();
    assert_eq!(actor, ("local-user".into(), "profile-operator".into()));
    drop(db);
    assert!(get(addr, PATH, &ordinary).await.starts_with("HTTP/1.1 403"));
    assert!(get(addr, PATH, &plugins).await.starts_with("HTTP/1.1 401"));
    assert!(
        get(addr, PATH, &bootstrap)
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(
        get(addr, PATH, &approvals)
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(
        get(addr, PATH, &format!("{operator}Origin: http://{addr}\r\n"))
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(
        get(
            addr,
            PATH,
            &format!("{operator}Sec-Fetch-Site: same-origin\r\n")
        )
        .await
        .starts_with("HTTP/1.1 401")
    );
    assert!(
        get(addr, "/api/v1/status", &operator)
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(
        get(addr, &format!("{PATH}/update"), &operator)
            .await
            .starts_with("HTTP/1.1 401")
    );
    for denied in [
        &format!("{PATH}/unknown"),
        "/api/v1/sessions",
        "/api/v1/auth/browser/issue",
        "/api/v1/plugins/sample.tool/disable",
        "/api/v1/approvals/approval-turn-00000000000000000000000000000000/respond",
    ] {
        assert!(
            request(addr, "POST", denied, &operator, "{}")
                .await
                .starts_with("HTTP/1.1 401"),
            "{denied}"
        );
    }
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serving)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
