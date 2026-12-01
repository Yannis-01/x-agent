//! 可信原生撤销走单一回环入口，并绑定完整签名包回执。

use super::*;
use axum::{
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use core_sdk::{PluginEmergencyOperator, PluginEmergencyRevocation};
use serde_json::Value;
use std::{
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
};

const ROUTE: &str = "/api/v1/plugins/{id}/emergency-revoke";
const PLUGIN: &str = "fixture.worker";
const TOKEN: &str = "fixture-native-launcher";
const AT: u64 = 1_700_000_000;

#[path = "plugin_emergency/progress.rs"]
mod progress;

fn command() -> PluginEmergencyRevocation {
    PluginEmergencyRevocation {
        version: "1.2.3".into(),
        package_sha256: "a".repeat(64),
        reason: "签名包行为异常".into(),
    }
}

fn reply(id: &str) -> Value {
    json!({
        "plugin_id": id, "version":"1.2.3", "package_sha256":"a".repeat(64),
        "revoked_at_unix_seconds":AT, "status":"revoked"
    })
}

#[tokio::test]
async fn launcher_revokes_exact_package_without_other_permissions() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reports = seen.clone();
    let routes = Router::new().route(
        ROUTE,
        post(
            move |Path(id): Path<String>, headers: HeaderMap, Json(body): Json<Value>| {
                let reports = reports.clone();
                async move {
                    assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {TOKEN}"));
                    assert!(!headers.contains_key(header::ORIGIN));
                    assert!(!headers.contains_key(header::COOKIE));
                    assert!(!headers.contains_key("x-codeagent-csrf"));
                    assert_eq!(id, PLUGIN);
                    assert_eq!(
                        body,
                        json!({
                            "version":"1.2.3", "package_sha256":"a".repeat(64),
                            "reason":"签名包行为异常", "confirm":true
                        })
                    );
                    reports.lock().unwrap().push(body);
                    Json(reply(&id))
                }
            },
        ),
    );
    let (address, task) = listen(routes).await;
    let operator = PluginEmergencyOperator::from_launcher_token(address, TOKEN).unwrap();
    for _ in 0..2 {
        let receipt = operator.revoke(PLUGIN, &command()).await.unwrap();
        assert_eq!(serde_json::to_value(receipt).unwrap(), reply(PLUGIN));
    }
    assert_eq!(seen.lock().unwrap().len(), 2);
    task.abort();
}

#[tokio::test]
async fn rejects_invalid_commands_and_mismatched_or_malformed_receipts() {
    let routes =
        Router::new().route(
            ROUTE,
            post(|Path(id): Path<String>| async move {
                let mut body = reply(&id);
                match id.as_str() {
                "foreign-plugin" => body["plugin_id"] = json!("another"),
                "foreign-version" => body["version"] = json!("1.2.4"),
                "foreign-digest" => body["package_sha256"] = json!("b".repeat(64)),
                "wrong-status" => body["status"] = json!("pending"),
                "invalid-time" => body["revoked_at_unix_seconds"] = json!(0),
                "future-bound" => body["revoked_at_unix_seconds"] = json!(253_402_300_800_i64),
                "unknown-field" => body["reason"] = json!("unexpected"),
                "missing-field" => { body.as_object_mut().unwrap().remove("version"); }
                "wrong-http-status" => return (StatusCode::ACCEPTED, Json(body)).into_response(),
                "wrong-content-type" => return body.to_string().into_response(),
                "wrong-charset" => return (
                    [(header::CONTENT_TYPE, "application/json; charset=utf-16")], body.to_string(),
                ).into_response(),
                "oversized-receipt" => return (
                    [(header::CONTENT_TYPE, "application/json")],
                    format!("{body}{}", " ".repeat(2048)),
                ).into_response(),
                "forbidden-launcher" => return (StatusCode::FORBIDDEN, Json(json!({
                    "code":"permission_denied", "message":"launcher required", "retryable":false
                }))).into_response(),
                _ => panic!("无效请求到达服务端"),
            };
                Json(body).into_response()
            }),
        );
    let (address, task) = listen(routes).await;
    let operator = PluginEmergencyOperator::from_launcher_token(address, TOKEN).unwrap();
    for id in [
        "foreign-plugin",
        "foreign-version",
        "foreign-digest",
        "wrong-status",
        "invalid-time",
        "future-bound",
        "unknown-field",
        "missing-field",
        "wrong-http-status",
        "wrong-content-type",
        "wrong-charset",
        "oversized-receipt",
    ] {
        assert!(operator.revoke(id, &command()).await.is_err(), "{id}");
    }
    let denied = operator
        .revoke("forbidden-launcher", &command())
        .await
        .unwrap_err();
    assert!(matches!(denied, ClientError::Api(problem) if problem.status == 403));
    for (id, bad) in [
        ("../other", command()),
        (
            "unused",
            PluginEmergencyRevocation {
                package_sha256: "A".repeat(64),
                ..command()
            },
        ),
        (
            "unused",
            PluginEmergencyRevocation {
                version: "../other".into(),
                ..command()
            },
        ),
        (
            "unused",
            PluginEmergencyRevocation {
                reason: "界".repeat(86),
                ..command()
            },
        ),
        (
            "unused",
            PluginEmergencyRevocation {
                reason: "\n".into(),
                ..command()
            },
        ),
    ] {
        assert!(matches!(
            operator.revoke(id, &bad).await,
            Err(ClientError::Protocol(_))
        ));
    }
    assert!(matches!(
        PluginEmergencyOperator::from_launcher_token("192.0.2.5:1234".parse().unwrap(), TOKEN),
        Err(ClientError::NonLoopback)
    ));
    task.abort();
}

#[tokio::test]
async fn cli_requires_confirmation_and_rejects_missing_credentials() {
    let seen = Arc::new(Mutex::new(0));
    let reports = seen.clone();
    let routes = Router::new().route(
        ROUTE,
        post(
            move |Path(id): Path<String>, headers: HeaderMap, Json(body): Json<Value>| {
                let reports = reports.clone();
                async move {
                    *reports.lock().unwrap() += 1;
                    assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {TOKEN}"));
                    assert_eq!(body["confirm"], true);
                    Json(reply(&id))
                }
            },
        ),
    );
    let (address, task) = listen(routes).await;
    let digest = "a".repeat(64);
    let mut args = vec![
        "plugin",
        "emergency-revoke",
        PLUGIN,
        "1.2.3",
        &digest,
        "--reason",
        "恶意行为",
    ];
    let rejected = run_cli(address, Some(TOKEN), &args).await;
    assert!(!rejected.status.success());
    args.push("--confirm");
    let unprivileged = run_cli(address, None, &args).await;
    assert!(!unprivileged.status.success());
    assert!(String::from_utf8_lossy(&unprivileged.stderr).contains("CODEAGENT_BEARER_TOKEN"));
    assert_eq!(*seen.lock().unwrap(), 0);
    let success = run_cli(address, Some(TOKEN), &args).await;
    assert!(
        success.status.success(),
        "{}",
        String::from_utf8_lossy(&success.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&success.stdout).unwrap(),
        reply(PLUGIN)
    );
    assert_eq!(*seen.lock().unwrap(), 1);
    task.abort();
}

async fn run_cli(address: SocketAddr, token: Option<&str>, args: &[&str]) -> Output {
    let args: Vec<String> = args.iter().map(|arg| (*arg).into()).collect();
    let token = token.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-client"));
        command
            .args(args)
            .env("CODEAGENT_ADDRESS", address.to_string())
            .stdin(Stdio::null());
        if let Some(token) = token {
            command.env("CODEAGENT_BEARER_TOKEN", token);
        } else {
            command.env_remove("CODEAGENT_BEARER_TOKEN");
        }
        command.output().unwrap()
    })
    .await
    .unwrap()
}
