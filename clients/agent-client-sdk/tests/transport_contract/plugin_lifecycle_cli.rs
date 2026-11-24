//! 通过真实本机 CLI 验证明确确认、取消及丢失回执后的重复请求。

use super::listen;
use axum::{
    Json, Router,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    io::Write,
    net::SocketAddr,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const PLUGIN: &str = "example.cli";

#[tokio::test]
async fn cli_requires_confirmation_and_preserves_revision_and_token_on_retries() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let capture = calls.clone();
    let state = get(
        |Path(plugin): Path<String>, headers: HeaderMap| async move {
            assert_eq!(plugin, PLUGIN);
            assert_eq!(headers[header::AUTHORIZATION], "Bearer test-launcher");
            Json(json!({
                "plugin_id": PLUGIN, "revision": 4,
                "active_version": "2.0.0", "active_package_sha256": "a".repeat(64),
                "previous_version": "1.0.0", "previous_package_sha256": "b".repeat(64),
            }))
        },
    );
    let change = post(
        move |Path((plugin, action)): Path<(String, String)>, Json(input): Json<Value>| {
            let capture = capture.clone();
            async move {
                assert_eq!(plugin, PLUGIN);
                let target = if action == "rollback" {
                    ("1.0.0", 'b')
                } else {
                    ("2.0.0", 'a')
                };
                let mut output = json!({"plugin_id": PLUGIN, "action": action,
                "target_version": target.0, "package_sha256": target.1.to_string().repeat(64)});
                let mut calls = capture.lock().unwrap();
                if input.get("confirmation_token").is_none() {
                    output["state"] = json!("confirmation_required");
                    output["revision"] = json!(4);
                    output["confirmation_token"] = json!("c".repeat(64));
                    if action == "rollback" {
                        output["requires_state_migration"] = json!(true);
                    }
                    output["expires_at_unix_seconds"] = json!(
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap()
                            .as_secs()
                            + 60
                    );
                } else if calls
                    .last()
                    .is_some_and(|previous: &Value| previous.get("confirmation_token").is_none())
                {
                    calls.push(input);
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"code":"temporarily_unavailable","retryable":true})),
                    );
                } else {
                    output["state"] = json!("applied");
                    output["revision"] = json!(5);
                    output["active_version"] = json!("1.0.0");
                    output["active_package_sha256"] = json!("b".repeat(64));
                    output["previous_version"] = json!("2.0.0");
                    output["previous_package_sha256"] = json!("a".repeat(64));
                }
                calls.push(input);
                (StatusCode::ACCEPTED, Json(output))
            }
        },
    );
    let routes = Router::new()
        .route("/api/v1/plugins/{plugin}/runtime", state)
        .route("/api/v1/plugins/{plugin}/{action}", change);
    let (address, server) = listen(routes).await;
    let declined = run_cli(address, "disable", "no\n").await;
    assert!(!declined.status.success());
    assert!(declined.stdout.is_empty());

    let applied = run_cli(address, "rollback", "yes\nyes\n").await;
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    assert!(!String::from_utf8_lossy(&applied.stderr).contains(&"c".repeat(64)));
    assert!(String::from_utf8_lossy(&applied.stderr).contains("此操作需要迁移插件状态"));
    let receipt: Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(receipt["action"], "rollback");
    assert_eq!(receipt["target_version"], "1.0.0");

    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0]["target_version"], "2.0.0");
    assert!(calls[0].get("confirmation_token").is_none());
    assert_eq!(calls[1]["target_version"], "1.0.0");
    assert_eq!(calls[1]["expected_revision"], 4);
    let mut expected = calls[1].clone();
    expected["confirmation_token"] = json!("c".repeat(64));
    assert_eq!(calls[2], expected);
    assert_eq!(calls[3], expected);
    server.abort();
}

async fn run_cli(address: SocketAddr, action: &'static str, replies: &'static str) -> Output {
    tokio::task::spawn_blocking(move || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(["plugin", action, PLUGIN, action, &format!("key-{action}")])
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", "test-launcher")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(replies.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}
