//! 运维报告保留受限证据，兼容原有聚合接口。

use super::*;
use axum::http::{HeaderMap, StatusCode};
use serde_json::Value;
use std::process::Command;

#[tokio::test]
async fn projects_only_safe_plugin_startup_failures_and_distinguishes_empty_evidence() {
    let expected = json!([{"plugin_id":"test.worker","version":"1.2.3-rc.1+ci","code":"worker_startup_failed"},
        {"plugin_id":"test.worker","version":"1.2.3-rc.1+ci","code":"wasi_package_unavailable"}]);
    let known = expected.clone();
    let app = Router::new().route(
        "/api/v1/recovery/report",
        get(move |headers: HeaderMap| {
            let mut entries = known.clone();
            async move {
                match headers["authorization"].to_str().unwrap() {
                    "Bearer native" => entries[0]["detail"] = json!("remove-raw-path-and-error"),
                    "Bearer empty" => entries = json!([]),
                    "Bearer invalid-identity" => entries[0]["plugin_id"] = json!("C:/credentials"),
                    "Bearer invalid-version" => entries[0]["version"] = json!("1.2.3/path-secret"),
                    "Bearer invalid-code" => entries[0]["code"] = json!("raw-error-message"),
                    "Bearer duplicate" => entries[1]["code"] = json!("worker_package_unavailable"),
                    "Bearer null-evidence" => entries = Value::Null,
                    "Bearer malformed-evidence" => entries[0] = json!("unexpected-private-path"),
                    "Bearer too-many" => {
                        entries = json!(
                            (0..65)
                                .map(|index| json!({"plugin_id":format!("worker-{index}"),
                    "version":"1.0.0","code":"worker_startup_failed"}))
                                .collect::<Vec<_>>()
                        )
                    }
                    _ => panic!("unexpected credential"),
                }
                Json(
                    json!({"state":"Ready","sessions_checked":0,"issues":0,"recoverable_turns":0,
                "unknown_side_effects":0,"global_issues":[],"global_issues_truncated":false,
                "sessions":[],"sessions_truncated":false,"plugin_recovery_issues":entries}),
                )
            }
        }),
    );
    let (address, task) = listen(app).await;
    for (credential, expected) in [("native", expected), ("empty", json!([]))] {
        let client = Client::connect(address, Some(credential)).await.unwrap();
        let report = serde_json::to_value(client.recovery_report().await.unwrap()).unwrap();
        assert_eq!(report["plugin_recovery_issues"], expected);
        assert!(!report.to_string().contains("remove-raw-path-and-error"));
    }
    for credential in [
        "invalid-identity",
        "invalid-version",
        "invalid-code",
        "duplicate",
        "null-evidence",
        "malformed-evidence",
        "too-many",
    ] {
        let client = Client::connect(address, Some(credential)).await.unwrap();
        let error = client.recovery_report().await.unwrap_err();
        match &error {
            ClientError::Protocol(message) => {
                assert_eq!(*message, "invalid plugin recovery evidence")
            }
            ClientError::Decode(source) => {
                assert!(
                    source
                        .to_string()
                        .contains("invalid plugin recovery evidence")
                );
            }
            _ => panic!("{error:?}"),
        }
        let diagnostic = format!("{error:?}");
        for private in [
            "C:/credentials",
            "path-secret",
            "raw-error-message",
            "unexpected-private-path",
        ] {
            assert!(!diagnostic.contains(private), "{diagnostic}");
        }
    }
    task.abort();
}

#[tokio::test]
async fn reads_and_prints_only_bounded_and_session_bound_recovery_evidence() {
    let summary =
        json!({"state":"RecoveryError","sessions_checked":1,"issues":2,"recoverable_turns":2});
    let old = summary.clone();
    let mut known = summary;
    known["sessions_truncated"] = json!(false);
    known["unknown_side_effects"] = json!(1);
    known["global_issues"] = json!([{"code":"sqlite_integrity_failed","sequence":null}]);
    known["global_issues_truncated"] = json!(false);
    known["sessions"] = json!([{"session_id":"session","observed_event_cursor":"session:12",
        "snapshot":{"snapshot_id":"snap","sequence":9},"recoverable_turns":2,"unknown_side_effects":1,
        "issues":[{"code":"event_payload_invalid","sequence":12}],"issues_truncated":false}]);
    let valid = known.clone();
    let app = Router::new()
        .route(
            "/api/v1/recovery",
            get(move || {
                let old = old.clone();
                async move { Json(old) }
            }),
        )
        .route(
            "/api/v1/recovery/report",
            get(move |headers: HeaderMap| {
                let mut body = valid.clone();
                async move {
                    match headers["authorization"].to_str().unwrap() {
                        "Bearer launcher" => {
                            body["sessions"][0]["private"] = json!("do-not-print");
                            body["sessions"][0]["snapshot"]["body"] = json!("do-not-print");
                            body["sessions"][0]["issues"][0]["detail"] = json!("do-not-print");
                            body["global_issues"][0]["detail"] = json!("do-not-print");
                        }
                        "Bearer wrong-session" => {
                            body["sessions"][0]["observed_event_cursor"] = json!("another:12")
                        }
                        "Bearer too-many" => {
                            body["sessions_checked"] = json!(51);
                            body["sessions"] = json!(vec![body["sessions"][0].clone(); 51]);
                        }
                        "Bearer overcount" => {
                            body["sessions"][0]["unknown_side_effects"] = json!(2)
                        }
                        "Bearer ordinary" => {
                            return (
                                StatusCode::FORBIDDEN,
                                Json(json!({"code":"permission_denied"})),
                            );
                        }
                        _ => panic!("unexpected credential"),
                    }
                    (StatusCode::OK, Json(body))
                }
            }),
        );
    let (address, task) = listen(app).await;
    let client = Client::connect(address, Some("launcher")).await.unwrap();
    let report = client.recovery_report().await.unwrap();
    assert_eq!(serde_json::to_value(report).unwrap(), known);
    let cli = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(["recovery", "report"])
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", "launcher")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(cli.status.success(), "{:?}", cli.stderr);
    assert_eq!(serde_json::from_slice::<Value>(&cli.stdout).unwrap(), known);
    for token in ["wrong-session", "too-many", "overcount"] {
        let client = Client::connect(address, Some(token)).await.unwrap();
        assert!(
            matches!(
                client.recovery_report().await,
                Err(ClientError::Protocol(_))
            ),
            "{token}"
        );
    }
    let ordinary = Client::connect(address, Some("ordinary")).await.unwrap();
    assert!(
        matches!(ordinary.recovery_report().await, Err(ClientError::Api(error)) if error.status == 403)
    );
    assert_eq!(
        ordinary.recovery_status().await.unwrap().sessions_checked,
        1
    );
    task.abort();
}
