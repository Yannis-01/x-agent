//! 手动健康检查沿用实际监听、设备权限和浏览器同源边界。

use super::*;
use core_bootstrap::device_credentials::TokenScope;
use serde_json::Value;

#[path = "manual_health/model.rs"]
mod model;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn manual_health_reports_only_registered_checks_under_real_authentication() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("health-device", "local-user", "fixture")
        .unwrap();
    let token = credentials
        .issue_token(
            "health-device",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let proof = credentials.browser_csrf_proof(token.expose_secret());
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let path = "/api/v1/status/health-check";
    let read = format!("Authorization: Bearer {}\r\n", token.expose_secret());
    let caps = get(address, "/api/v1/capabilities", &read).await;
    assert!(caps.contains("manual_health_check"));
    let json = format!("{read}Content-Type: application/json\r\nOrigin: http://{address}\r\n");
    assert!(
        request(address, "POST", path, &json, "{}")
            .await
            .starts_with("HTTP/1.1 403")
    );
    let headers = format!("{json}X-CodeAgent-CSRF: {proof}\r\n");
    for invalid in [r#"{"target":"unknown"}"#, "[]", "null"] {
        assert!(
            request(address, "POST", path, &headers, invalid)
                .await
                .starts_with("HTTP/1.1 400"),
            "{invalid}"
        );
    }
    let body = request(address, "POST", path, &headers, "{}").await;
    assert!(body.starts_with("HTTP/1.1 200"), "{body}");
    let report: Value = serde_json::from_str(body.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(report["process"], "healthy");
    assert_eq!(report["cordis"], "healthy");
    assert_eq!(report["sqlite"], "healthy");
    assert_eq!(report["plugins"], serde_json::json!([]));
    assert_eq!(report["external_dependencies"], "not_checked");
    assert!(report.get("model_dependency").is_none());

    // 聚合健康无法判别漏挂的内建服务。核对正常启动装配的活动服务数量。
    let status = get(address, "/api/v1/status", &read).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    let status: Value = serde_json::from_str(status.split_once("\r\n\r\n").unwrap().1).unwrap();
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();

    assert_eq!(
        status["observations"]["cordis"],
        serde_json::json!({
            "active_fibers": 48,
            "pending_fibers": 0,
            "transitioning_fibers": 0,
            "unavailable_fibers": 0
        })
    );
}
