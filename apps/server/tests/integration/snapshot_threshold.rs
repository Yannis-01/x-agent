//! 验证生产服务在非 Turn 终态事实提交后也检查快照阈值。

#[path = "../support/recovery_http.rs"]
mod test_http;

use axum::{Json, Router, routing::post};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::{ArtifactGateway, LocalService};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, time::Duration};
use test_http::{TOKEN, json_body, request};
use tokio::{
    net::TcpListener,
    sync::{Notify, oneshot},
    time::timeout,
};

const BUDGET: Duration = Duration::from_secs(3);
const SESSION: &str = "/api/v1/sessions/threshold";

#[tokio::test]
async fn committed_branch_facts_trigger_a_snapshot_without_starting_a_turn() {
    let data = tempfile::tempdir().unwrap();
    let service = open(data.path(), 2).await;
    let addr = service.local_addr().unwrap();
    let (signal, stopping) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));
    create_session_after_initial_backup(addr).await;

    branch(addr, "one").await;
    assert!(snapshot(addr).await["snapshot_id"].is_null());
    branch(addr, "two").await;
    let actual = await_snapshot(addr, 2).await;
    let view: Value = serde_json::from_str(actual["snapshot_json"].as_str().unwrap()).unwrap();
    assert!(
        view["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|branch| branch["branch_id"] == "one")
    );
    assert!(
        view["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|branch| branch["branch_id"] == "two")
    );
    branch(addr, "two").await;
    let replay = snapshot(addr).await;
    assert_eq!(replay["snapshot_id"], actual["snapshot_id"]);
    assert_eq!(event_head(addr).await["event_type"], "BranchCreated");
    assert_eq!(event_head(addr).await["sequence"], 2);
    signal.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn provider_start_is_snapshotted_while_the_request_is_still_active() {
    let data = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", None).unwrap();
    let entered = std::sync::Arc::new(Notify::new());
    let request_arrived = entered.clone();
    let release = std::sync::Arc::new(Notify::new());
    let response_allowed = release.clone();
    let upstream = tokio::spawn(async move {
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move || async move {
                request_arrived.notify_one();
                response_allowed.notified().await;
                Json(json!({
                    "choices": [{"finish_reason":"stop","message":{"role":"assistant","content":"fixture result"}}],
                    "usage": {"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}
                }))
            }),
        );
        axum::serve(listener, router).await.unwrap();
    });
    let service = open(data.path(), 1).await;
    let addr = service.local_addr().unwrap();
    let (signal, stopping) = oneshot::channel();
    let task = tokio::spawn(
        service.serve_with_model(model, ArtifactGateway::default(), async {
            let _ = stopping.await;
        }),
    );
    create_session_after_initial_backup(addr).await;
    let submitted = request(
        addr,
        "POST",
        &format!("{SESSION}/turns"),
        r#"{"request_id":"threshold-test","idempotency_key":"threshold-test","input":"fixture"}"#,
    )
    .await;
    assert!(submitted.starts_with("HTTP/1.1 202"), "{submitted}");
    timeout(BUDGET, entered.notified()).await.unwrap();

    let head = event_head(addr).await;
    assert_eq!(head["event_type"], "ProviderCallStarted");
    let actual = await_snapshot(addr, head["sequence"].as_u64().unwrap()).await;
    assert!(actual["snapshot_id"].is_string());
    release.notify_one();
    timeout(BUDGET, async {
        while event_head(addr).await["event_type"] != "TurnCompleted" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("释放模型夹具后应该正常完成 Turn");
    signal.send(()).unwrap();
    timeout(BUDGET * 2, task).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

async fn open(path: &Path, event_threshold: u64) -> LocalService {
    let mut profile = codeagent_plugin_configuration_and_feature_flags::Profile::default();
    profile.storage.snapshot_fact_threshold = event_threshold;
    LocalService::open_with_profile(path, "127.0.0.1:0".parse().unwrap(), TOKEN, &profile)
        .await
        .unwrap()
}

async fn create_session_after_initial_backup(addr: SocketAddr) {
    timeout(Duration::from_secs(10), async {
        loop {
            let status = json_body(&request(addr, "GET", "/api/v1/status", "").await);
            if status["last_successful_full_backup_unix_seconds"].is_number() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("首次每日备份应在写夹具前完成");
    let response = request(
        addr,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"threshold"}"#,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 201"), "{response}");
}

async fn branch(addr: SocketAddr, name: &str) {
    let response = request(
        addr,
        "POST",
        &format!("{SESSION}/branches"),
        &json!({"branch_id":name}).to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 201"), "{response}");
}

async fn snapshot(addr: SocketAddr) -> Value {
    json_body(&request(addr, "GET", &format!("{SESSION}/snapshot"), "").await)
}

async fn event_head(addr: SocketAddr) -> Value {
    let page = json_body(&request(addr, "GET", &format!("{SESSION}/events"), "").await);
    page["events"].as_array().unwrap().last().unwrap().clone()
}

async fn await_snapshot(addr: SocketAddr, head: u64) -> Value {
    timeout(BUDGET, async {
        loop {
            let actual = snapshot(addr).await;
            if actual["snapshot_id"].is_string() && actual["last_sequence"].as_u64() == Some(head) {
                return actual;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("独立领域事实达到阈值后应在线生成快照")
}
