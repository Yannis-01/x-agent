//! 验证托管服务对投递状态的只读投影，使用预置收据，不打开实际系统通知。

use super::{LocalService, TOKEN, get, loopback, oneshot, timeout};
use serde_json::{Value, json};
use std::io::Write;

#[tokio::test]
async fn only_managed_services_project_the_desktop_delivery_receipt() {
    let directory = tempfile::tempdir().unwrap();
    let receipt = json!({"state":"unavailable","occurred_at":1_700_000_000_u64});
    let mut file = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
    write!(file, "{}", json!({"schema":1,"seen":{},"last":receipt})).unwrap();
    file.persist(
        directory
            .path()
            .join("desktop-notification-deliveries.json"),
    )
    .unwrap();

    let mut base_fibers = 0;
    for managed in [false, true] {
        let mut service = LocalService::open(directory.path(), loopback(), TOKEN)
            .await
            .unwrap();
        if managed {
            service = service.with_desktop_notifications();
        }
        let address = service.local_addr().unwrap();
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(service.serve_until(async {
            let _ = stopping.await;
        }));
        let response = get(
            address,
            "/api/v1/status",
            &format!("Authorization: Bearer {TOKEN}\r\n"),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let body: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(
            body.get("desktop_notification_delivery"),
            managed.then_some(&receipt)
        );
        let active = body["observations"]["cordis"]["active_fibers"]
            .as_u64()
            .unwrap();
        if managed {
            assert_eq!(active, base_fibers + 1, "投递任务需要一个独立的活动 Fiber");
        } else {
            base_fibers = active;
        }
        stop.send(()).unwrap();
        timeout(std::time::Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
