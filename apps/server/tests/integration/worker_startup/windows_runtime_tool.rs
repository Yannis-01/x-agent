//! 由真实模型和 Worker 验证换版时在途 Turn 保留原租约。

use super::{
    http::http,
    runtime_lifecycle::{LAUNCHER, assert_applied, confirmed_body, manage, snapshot},
    *,
};
use axum::{Json, Router, routing::post};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc};
use tokio::{
    net::TcpListener,
    sync::{Mutex, oneshot},
    time::timeout,
};

#[path = "windows_runtime_tool/approval.rs"]
mod approval;
#[path = "windows_runtime_tool/capacity.rs"]
mod capacity;
#[path = "windows_runtime_tool/collision.rs"]
mod collision;
#[path = "windows_runtime_tool/crash_recovery.rs"]
mod crash_recovery;
#[path = "windows_runtime_tool/emergency_revoke.rs"]
mod emergency_revoke;
#[path = "windows_runtime_tool/memory_lifecycle.rs"]
mod memory_lifecycle;
#[path = "windows_runtime_tool/process_resources.rs"]
mod process_resources;
#[path = "windows_runtime_tool/retry.rs"]
mod retry;
#[path = "windows_runtime_tool/revoked_replacement.rs"]
mod revoked_replacement;
#[path = "windows_runtime_tool/rollover.rs"]
mod rollover;
use rollover::exercise_online_upgrade;
#[path = "windows_runtime_tool/stateful.rs"]
mod stateful;
#[path = "windows_runtime_tool/stateful_activation.rs"]
mod stateful_activation;
#[path = "windows_runtime_tool/stateful_revocation.rs"]
mod stateful_revocation;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn online_tool_upgrade_keeps_inflight_turn_on_original_worker() {
    assert!(exercise_online_upgrade(false).await.is_none());
}

fn install(data: &Path, version: &str) -> (String, TrustedKeyRing) {
    let (zip, trust) = signed_fixture_version(data, version, false, "uppercase", false, false);
    let file = data.join(format!("upper-{version}.zip"));
    std::fs::write(&file, &zip).unwrap();
    install_local_plugin(data, &file, &trust).unwrap();
    (hex::encode(Sha256::digest(&zip)), trust)
}

async fn submit(address: SocketAddr, id: &str) {
    submit_input(address, id, id).await;
}

async fn submit_input(address: SocketAddr, id: &str, input: &str) {
    let create = http(
        address,
        "POST",
        "/api/v1/sessions",
        &json!({"session_id": id}).to_string(),
    )
    .await;
    assert!(create.starts_with("HTTP/1.1 201"), "{create}");
    let admit = http(
        address,
        "POST",
        &format!("/api/v1/sessions/{id}/turns"),
        &json!({
            "request_id": id, "idempotency_key": id, "input": input, "client_capabilities": []
        })
        .to_string(),
    )
    .await;
    assert!(admit.starts_with("HTTP/1.1 202"), "{admit}");
}

async fn verify_completion(address: SocketAddr, id: &str) {
    timeout(Duration::from_secs(8), async {
        loop {
            let events = http(address, "GET", &format!("/api/v1/sessions/{id}/events"), "").await;
            assert!(!events.contains("TurnFailed"), "{id} {events}");
            if events.contains("TurnCompleted") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("未观察到 {id} 完成"));
}
