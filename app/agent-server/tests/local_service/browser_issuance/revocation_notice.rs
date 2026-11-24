//! 浏览器撤销通知以服务器事实为准，重新登录不会丢失或复现已确认的通知。

use super::*;

const INBOX: &str = "/api/v1/notifications";
const REVOKED_DEVICE: &str = "fixture-revoked-browser-device";

#[tokio::test]
async fn browser_relogin_projects_committed_device_revocation_without_credentials_or_device_ids() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let devices = service.device_credentials().unwrap();
    devices
        .register_device(REVOKED_DEVICE, "local-user", "fixture")
        .unwrap();
    let issuer = devices
        .issue_token(
            REVOKED_DEVICE,
            &[TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write],
            Duration::from_secs(120),
        )
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let launcher = json_headers(TOKEN);
    let issuer_headers = json_headers(issuer.expose_secret());
    let first = browser_login(addr, &issuer_headers).await;
    let pending = issue(addr, &issuer_headers).await;
    let previous = browser_headers(addr, &first);
    let revoke_path = format!("/api/v1/auth/devices/{REVOKED_DEVICE}/revoke");
    for _ in 0..2 {
        let reply = request(addr, "POST", &revoke_path, &launcher, r#"{"confirm":true}"#).await;
        assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    }
    assert!(
        get(addr, INBOX, &previous)
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(redeem(addr, &pending).await.starts_with("HTTP/1.1 401"));

    let current = browser_login(addr, &launcher).await;
    let browser = browser_headers(addr, &current);
    let reply = get(addr, INBOX, &browser).await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    for forbidden in [
        REVOKED_DEVICE,
        issuer.expose_secret(),
        first["token"].as_str().unwrap(),
        pending["nonce"].as_str().unwrap(),
    ] {
        assert!(!reply.contains(forbidden));
    }
    let page = response_body(&reply);
    let notices = page["notifications"].as_array().unwrap();
    assert_eq!(notices.len(), 1);
    let notice = &notices[0];
    assert_eq!(notice["category"], "security");
    assert_eq!(notice["state"], "pending");
    assert!(notice["session_id"].is_null());
    assert!(notice["turn_id"].is_null());
    assert_eq!(notice["title"], "本机设备已撤销");
    assert_eq!(
        notice["suggested_action"],
        "检查受影响设备的连接。其令牌和未兑换连接码已停用。"
    );

    let ack = format!(
        "{INBOX}/{}/acknowledge",
        notice["notification_id"].as_str().unwrap()
    );
    let command = json!({
        "event_id":notice["event_id"], "resource_version":notice["resource_version"],
        "request_id":"read-security-notice", "idempotency_key":"read-security-notice",
    })
    .to_string();
    assert!(
        request(addr, "POST", &ack, &browser, &command)
            .await
            .starts_with("HTTP/1.1 403")
    );
    let browser = format!(
        "{browser}X-CodeAgent-CSRF: {}\r\n",
        current["csrf_token"].as_str().unwrap()
    );
    let read = request(addr, "POST", &ack, &browser, &command).await;
    assert!(read.starts_with("HTTP/1.1 200"), "{read}");
    assert_eq!(response_body(&read)["state"], "acknowledged");
    let logout = request(addr, "POST", "/api/v1/auth/logout", &browser, "{}").await;
    assert!(logout.starts_with("HTTP/1.1 204"), "{logout}");

    let later = browser_login(addr, &launcher).await;
    let page = get(addr, INBOX, &browser_headers(addr, &later)).await;
    assert_eq!(
        response_body(&page),
        json!({"notifications":[],"next_after":null})
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

async fn issue(addr: SocketAddr, issuer: &str) -> Value {
    let response = request(addr, "POST", ISSUE, issuer, "{}").await;
    assert!(
        response.starts_with("HTTP/1.1 201"),
        "{}",
        response.lines().next().unwrap()
    );
    response_body(&response)
}

async fn redeem(addr: SocketAddr, issued: &Value) -> String {
    request(
        addr,
        "POST",
        REDEEM,
        &format!("Content-Type: application/json\r\nOrigin: http://{addr}\r\n"),
        &json!({"device_id":issued["device_id"],"nonce":issued["nonce"]}).to_string(),
    )
    .await
}

async fn browser_login(addr: SocketAddr, issuer: &str) -> Value {
    let response = redeem(addr, &issue(addr, issuer).await).await;
    assert!(
        response.starts_with("HTTP/1.1 200"),
        "{}",
        response.lines().next().unwrap()
    );
    response_body(&response)
}

fn browser_headers(addr: SocketAddr, receipt: &Value) -> String {
    format!(
        "{}Origin: http://{addr}\r\n",
        json_headers(receipt["token"].as_str().unwrap())
    )
}
