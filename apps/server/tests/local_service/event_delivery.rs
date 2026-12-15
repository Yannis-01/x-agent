//! 未装配事件传输的独立路由不报告 event_delivery 观测。
//!
//! 真实传输（全局与工作区 SSE、原生与浏览器 WebSocket、票据流程）的 V2 事件投递与连接释放
//! 由 `tests/v2_loopback_turn.rs` 覆盖。

use super::{TOKEN, get, loopback};
use core_bootstrap::ServerState;
use serde_json::Value;
use std::time::Duration;
use tokio::{sync::oneshot, time::timeout};

const DEADLINE: Duration = Duration::from_secs(6);

#[tokio::test]
async fn uninstrumented_router_omits_event_delivery_instead_of_reporting_zero() {
    let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = core_bootstrap::router(ServerState::with_auth_token(TOKEN));
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
    });
    let response = get(
        addr,
        "/api/v1/status",
        &format!("Authorization: Bearer {TOKEN}\r\n"),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        body(&response)["observations"]
            .get("event_delivery")
            .is_none()
    );
    stop.send(()).unwrap();
    timeout(DEADLINE, running).await.unwrap().unwrap().unwrap();
}

fn body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}
