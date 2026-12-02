//! 固定 Profile 确认绑定，CLI 只预览字段和提交原请求。

use super::listen;
use axum::{
    Json, Router,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use core_sdk::{ProfileChange, ProfileCommand, ProfileOperator, ProfileStatus};
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

const API: &str = "/api/v1/admin/profile";
const YAML: &str = "rate_limit:\n  token_bucket_capacity: 17\n";

fn snapshot(revision: u64) -> String {
    format!("profile:{revision}:{}", "a".repeat(64))
}

#[tokio::test]
async fn profile_operator_confirms_the_original_command_and_pins_the_listener() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (address, service) = listen(profile_routes(requests.clone())).await;
    let (foreign, other_service) = listen(Router::new()).await;
    let operator = ProfileOperator::from_token(address, "profile-launch-fixture").unwrap();
    let ProfileStatus {
        revision,
        snapshot_id: _,
        previous_snapshot_id: _,
        schema_version: _,
        rate_limit,
        plugin_health: _,
    } = operator.status().await.unwrap();
    assert_eq!(revision, 4);
    assert_eq!(rate_limit.token_bucket_capacity, 20);
    let command = ProfileCommand {
        expected_revision: revision,
        request_id: "r".into(),
        idempotency_key: "k".into(),
        change: ProfileChange::Update(YAML.into()),
    };
    let preview = operator.prepare(&command).await.unwrap();
    assert_eq!(preview.fields(), ["rate_limit.token_bucket_capacity"]);
    assert!(!format!("{preview:?}").contains(&"b".repeat(64)));
    let other = ProfileOperator::from_token(foreign, "profile-launch-fixture").unwrap();
    assert!(other.confirm(&preview).await.is_err());
    for _ in 0..2 {
        assert_eq!(operator.confirm(&preview).await.unwrap().revision, 5);
    }
    let rollback = operator
        .prepare(&ProfileCommand {
            expected_revision: revision,
            request_id: "rollback-r".into(),
            idempotency_key: "rollback-k".into(),
            change: ProfileChange::Rollback,
        })
        .await
        .unwrap();
    assert_eq!(operator.confirm(&rollback).await.unwrap().revision, 5);
    let calls = requests.lock().unwrap();
    assert_eq!(calls.len(), 5);
    let mut expected = calls[0].clone();
    assert_eq!(expected["yaml"], YAML);
    assert!(expected.get("confirmation_token").is_none());
    expected["confirmation_token"] = json!("b".repeat(64));
    assert_eq!(calls[1], expected);
    assert_eq!(calls[1], calls[2]);
    assert!(calls[3].get("yaml").is_none());
    assert!(calls[4].get("yaml").is_none());
    assert_eq!(calls[4]["confirmation_token"], "b".repeat(64));
    service.abort();
    other_service.abort();
}

#[tokio::test]
async fn cli_reads_local_yaml_and_confirms_only_after_yes() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (address, service) = listen(profile_routes(requests.clone())).await;
    let mut yaml = tempfile::NamedTempFile::new().unwrap();
    yaml.write_all(YAML.as_bytes()).unwrap();
    let output = tokio::task::spawn_blocking(move || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(["profile", "update"])
            .arg(yaml.path())
            .args(["request", "key"])
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", "profile-launch-fixture")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"yes\n").unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let prompt = String::from_utf8_lossy(&output.stderr);
    assert!(prompt.contains("rate_limit.token_bucket_capacity"));
    assert!(!prompt.contains("token_bucket_capacity: 17"));
    assert!(!prompt.contains(&"b".repeat(64)));
    let calls = requests.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].get("confirmation_token").is_none());
    assert_eq!(calls[1]["confirmation_token"], "b".repeat(64));
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["snapshot_id"], snapshot(5));
    service.abort();
}

fn profile_routes(requests: Arc<Mutex<Vec<Value>>>) -> Router {
    Router::new().route(API, get(|headers: HeaderMap| async move {
        assert_eq!(headers[header::AUTHORIZATION], "Bearer profile-launch-fixture");
        Json(json!({"revision":4,"snapshot_id":snapshot(4),"previous_snapshot_id":snapshot(3),"schema_version":1,
            "rate_limit":{"token_bucket_capacity":20,"token_bucket_refill_per_second":5},
            "plugin_health":{"window_seconds":300,"error_rate_percent":5,"p95_baseline_multiplier":2,"cooldown_seconds":60},
            "feature_flags":{"example":true}}))
    })).route("/api/v1/admin/profile/{action}", post(move |Path(action): Path<String>, headers: HeaderMap, Json(body): Json<Value>| {
        let requests = requests.clone();
        async move {
            assert_eq!(headers[header::AUTHORIZATION], "Bearer profile-launch-fixture");
            assert!(!headers.contains_key(header::ORIGIN));
            assert_eq!(body.get("yaml").is_some(), action == "update");
            let preview = body.get("confirmation_token").is_none();
            requests.lock().unwrap().push(body);
            let reply = if preview { json!({"state":"confirmation_required", "revision":4,
                "confirmation_token":"b".repeat(64),"expires_in_seconds":60,"fields":["rate_limit.token_bucket_capacity"]}) }
                else { json!({"state":"applied","revision":5,"snapshot_id":snapshot(5)}) };
            (StatusCode::ACCEPTED, Json(reply))
        }
    }))
}
