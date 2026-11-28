//! 通过真实监听端口检查可信签发、精确来源及浏览器委托边界。

use super::*;
use core_bootstrap::device_credentials::TokenScope;
use serde_json::{Value, json};

const ISSUE: &str = "/api/v1/auth/browser/issue";
const REDEEM: &str = "/api/v1/auth/browser/redeem";

#[path = "browser_issuance/revocation_notice.rs"]
mod revocation_notice;

fn json_headers(token: &str) -> String {
    format!("Authorization: Bearer {token}\r\nContent-Type: application/json\r\n")
}

fn response_body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test]
async fn trusted_browser_code_issuers_are_native_only_and_delegate_read_write_once() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let access = service.device_credentials().unwrap();
    let addr = service.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let issued_by = |device, scopes: &[TokenScope]| {
        access
            .register_device(device, "local-user", "keychain://test-fixture")
            .unwrap();
        access
            .issue_token(device, scopes, Duration::from_secs(120))
            .unwrap()
    };
    let plain = issued_by("ordinary", &[TokenScope::Read, TokenScope::Write]);
    let managed = issued_by(
        "bootstrap-operator",
        &[TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write],
    );
    let reduced = issued_by(
        "bootstrap-incomplete",
        &[TokenScope::Bootstrap, TokenScope::Read],
    );
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let raw = json_headers(TOKEN);
    let managed_headers = json_headers(managed.expose_secret());
    assert!(
        request(
            addr,
            "POST",
            ISSUE,
            "Content-Type: application/json\r\n",
            "{}"
        )
        .await
        .starts_with("HTTP/1.1 401")
    );
    assert!(
        request(
            addr,
            "POST",
            ISSUE,
            &json_headers(plain.expose_secret()),
            "{}"
        )
        .await
        .starts_with("HTTP/1.1 401")
    );
    assert!(
        request(
            addr,
            "POST",
            ISSUE,
            &json_headers(reduced.expose_secret()),
            "{}"
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(
            addr,
            "POST",
            ISSUE,
            &format!("{raw}Origin: {origin}\r\n"),
            "{}"
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(
            addr,
            "POST",
            ISSUE,
            &format!("{managed_headers}Origin: {origin}\r\n"),
            "{}"
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(
            addr,
            "POST",
            ISSUE,
            &raw,
            r#"{"origin":"http://127.0.0.1:8766"}"#
        )
        .await
        .starts_with("HTTP/1.1 400")
    );
    assert!(
        get(addr, "/api/v1/status", &managed_headers)
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &managed_headers,
            r#"{"session_id":"invalid"}"#
        )
        .await
        .starts_with("HTTP/1.1 401")
    );

    for headers in [&raw, &managed_headers] {
        let response = request(addr, "POST", ISSUE, headers, "{}").await;
        assert!(
            response.starts_with("HTTP/1.1 201"),
            "{}",
            response.lines().next().unwrap()
        );
        assert!(response.contains("cache-control: no-store"));
        let code = response_body(&response);
        assert_eq!(code["origin"], origin);
        let device = code["device_id"].as_str().unwrap();
        if headers == &managed_headers {
            assert_eq!(device, "bootstrap-operator");
        }
        let nonce = code["nonce"].as_str().unwrap();
        assert_eq!(nonce.len(), 64);
        assert!(code.get("token").is_none());
        let request_body = json!({"device_id":device, "nonce":nonce}).to_string();
        let foreign = "Content-Type: application/json\r\nOrigin: http://127.0.0.1:1\r\n";
        assert!(
            request(addr, "POST", REDEEM, foreign, &request_body)
                .await
                .starts_with("HTTP/1.1 403")
        );
        let browser = format!("Content-Type: application/json\r\nOrigin: {origin}\r\n");
        let redeemed = request(addr, "POST", REDEEM, &browser, &request_body).await;
        assert!(redeemed.starts_with("HTTP/1.1 200"));
        let session = response_body(&redeemed);
        let token = session["token"].as_str().unwrap();
        let principal = access
            .authenticate(token, TokenScope::Read)
            .unwrap()
            .unwrap();
        assert_eq!(principal.device_id, device);
        assert_eq!(principal.scopes, [TokenScope::Read, TokenScope::Write]);
        assert!(
            request(addr, "POST", ISSUE, &json_headers(token), "{}")
                .await
                .starts_with("HTTP/1.1 401")
        );
        assert!(
            request(addr, "POST", REDEEM, &browser, &request_body)
                .await
                .starts_with("HTTP/1.1 401")
        );
    }
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
