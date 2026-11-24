//! 签发只访问当前回环接口，并故意把一次性连接码送到 CLI 标准输出。

use super::listen;
use agent_client_sdk::{BrowserBootstrap, ClientError};
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, header},
    routing::post,
};
use serde_json::{Value, json};
use std::process::Command;

const ISSUE: &str = "/api/v1/auth/browser/issue";
const NONCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ISSUER: &str = "bootstrap-fixture";

#[tokio::test]
async fn native_cli_gets_only_a_one_time_code_bound_to_its_listening_address() {
    let route = post(|headers: HeaderMap, Json(input): Json<Value>| async move {
        let origin = format!("http://{}", headers[header::HOST].to_str().unwrap());
        assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {ISSUER}"));
        assert!(!headers.contains_key(header::ORIGIN));
        assert_eq!(input, json!({}));
        (
            StatusCode::CREATED,
            Json(
                json!({"origin": origin, "device_id": "browser-device", "nonce": NONCE,
            "expires_at": 4_102_444_800_u64}),
            ),
        )
    });
    let (address, task) = listen(Router::new().route(ISSUE, route)).await;
    let bootstrap = BrowserBootstrap::from_token(address, ISSUER).unwrap();
    let code = bootstrap.issue().await.unwrap();
    assert_eq!(code.origin, format!("http://{address}"));
    assert_eq!(code.expose_nonce(), NONCE);
    assert!(!format!("{code:?}").contains(NONCE));
    let output = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(["browser", "code"])
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", ISSUER)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(output.status.success());
    let code: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(code["origin"], format!("http://{address}"));
    assert_eq!(code["device_id"], "browser-device");
    assert_eq!(code["nonce"], NONCE);
    assert!(code.get("token").is_none());
    assert!(!String::from_utf8_lossy(&output.stderr).contains(ISSUER));
    task.abort();
}

#[tokio::test]
async fn rejects_foreign_origin_and_malformed_code_without_exposing_credentials() {
    for foreign_origin in [true, false] {
        let route = post(move |headers: HeaderMap| async move {
            let (origin, nonce) = if foreign_origin {
                ("http://127.0.0.1:1".into(), NONCE)
            } else {
                (
                    format!("http://{}", headers[header::HOST].to_str().unwrap()),
                    "invalid",
                )
            };
            (
                StatusCode::CREATED,
                Json(json!({"origin":origin, "device_id":"browser-device",
                "nonce": nonce, "expires_at": 4_102_444_800_u64})),
            )
        });
        let (address, task) = listen(Router::new().route(ISSUE, route)).await;
        let bootstrap = BrowserBootstrap::from_token(address, ISSUER).unwrap();
        assert!(matches!(
            bootstrap.issue().await,
            Err(ClientError::Protocol(_))
        ));
        task.abort();
    }
}
