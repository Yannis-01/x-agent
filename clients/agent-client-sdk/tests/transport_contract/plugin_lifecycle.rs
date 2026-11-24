//! 插件管理请求仅绑定已安装 ZIP 的身份，确认重试携带同一命令。

use super::listen;
use agent_client_sdk::{ClientError, PluginAction, PluginChange, PluginOperator};
use axum::{
    Json, Router,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const PLUGIN: &str = "example.tool";
const VERSION: &str = "2.0.0";

#[path = "plugin_lifecycle/worker_dependencies.rs"]
mod worker_dependencies;
#[path = "plugin_lifecycle/worker_fault.rs"]
mod worker_fault;

fn command() -> PluginChange {
    PluginChange {
        request_id: "change-request".into(),
        idempotency_key: "change-key".into(),
        expected_revision: 4,
        target_version: VERSION.into(),
        package_sha256: "a".repeat(64),
    }
}

#[tokio::test]
async fn runtime_reads_legacy_and_fixed_worker_observations_without_accepting_invalid_metrics() {
    use agent_client_sdk::{WorkerBreaker, WorkerConnection, WorkerHealthState};
    let mut fixed = json!({
        "plugin_id": PLUGIN, "revision": 0, "active_version": VERSION,
        "active_package_sha256": "a".repeat(64),
        "previous_version": null, "previous_package_sha256": null,
    });
    let legacy = fixed.clone();
    fixed["worker_health"] = json!({
        "managed":false, "connection":"ready", "window":{
            "state":"unhealthy", "breaker":"open", "window_seconds":300,
            "samples":2, "error_rate_basis_points":5000,
            "p95_latency_ms":22, "baseline_latency_ms":null,
        }
    });
    let mut invalid = fixed.clone();
    invalid["worker_health"]["window"]["error_rate_basis_points"] = json!(10001);
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from([
        legacy, fixed, invalid,
    ])));
    let (address, task) = listen(Router::new().route(
        "/api/v1/plugins/{plugin}/runtime",
        get(move || {
            let reply = replies.lock().unwrap().pop_front().unwrap();
            async move { Json(reply) }
        }),
    ))
    .await;
    let client = PluginOperator::from_token(address, "test-launcher").unwrap();
    let runtime = client.runtime(PLUGIN).await.unwrap();
    assert!(runtime.worker_health.is_none());
    assert!(runtime.supports_management());
    let runtime = client.runtime(PLUGIN).await.unwrap();
    assert!(!runtime.supports_management());
    let health = runtime.worker_health.unwrap();
    assert_eq!(health.connection, WorkerConnection::Ready);
    assert!(health.resources.is_none());
    let window = health.window.unwrap();
    assert_eq!(
        (window.breaker, window.state),
        (WorkerBreaker::Open, WorkerHealthState::Unhealthy)
    );
    assert_eq!(window.error_rate_basis_points, 5000);
    assert!(matches!(
        client.runtime(PLUGIN).await,
        Err(ClientError::Protocol(_))
    ));
    task.abort();
}

#[tokio::test]
async fn runtime_reports_only_observed_resources_of_the_ready_process() {
    use agent_client_sdk::WorkerResources;

    let ready = json!({
        "plugin_id": PLUGIN, "revision": 0, "active_version": VERSION,
        "active_package_sha256": "a".repeat(64),
        "previous_version": null, "previous_package_sha256": null,
        "worker_health": {"managed":false,"connection":"ready", "resources": {
            "cpu_millis":17, "resident_memory_bytes":4096, "active_calls":0
        }},
    });
    let mut unavailable = ready.clone();
    unavailable["worker_health"]["connection"] = json!("unavailable");
    let mut empty = ready.clone();
    empty["worker_health"]["resources"] = json!({});
    let mut negative = ready.clone();
    negative["worker_health"]["resources"]["cpu_millis"] = json!(-1);
    let mut missing = ready.clone();
    missing["worker_health"]["resources"]["active_calls"] = Value::Null;
    let mut unexpected = ready.clone();
    unexpected["worker_health"]["resources"]["staging_path"] = json!("private/worker.exe");
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from([
        ready,
        unavailable,
        empty,
        negative,
        missing,
        unexpected,
    ])));
    let (address, task) = listen(Router::new().route(
        "/api/v1/plugins/{plugin}/runtime",
        get(move || {
            let reply = replies.lock().unwrap().pop_front().unwrap();
            async move { Json(reply) }
        }),
    ))
    .await;
    let client = PluginOperator::from_token(address, "test-launcher").unwrap();
    let ready = client.runtime(PLUGIN).await.unwrap().worker_health.unwrap();
    assert!(ready.window.is_none());
    assert_eq!(
        ready.resources,
        Some(WorkerResources {
            cpu_millis: Some(17),
            resident_memory_bytes: Some(4096),
            disk_used_bytes: None,
            active_calls: Some(0),
        })
    );
    for _ in 0..2 {
        assert!(matches!(
            client.runtime(PLUGIN).await,
            Err(ClientError::Protocol(_))
        ));
    }
    for _ in 0..3 {
        assert!(matches!(
            client.runtime(PLUGIN).await,
            Err(ClientError::Decode(_))
        ));
    }
    task.abort();
}

#[tokio::test]
async fn runtime_validates_wasi_observation_and_fixed_packages_are_read_only() {
    use agent_client_sdk::{WasiHealthState, WasiResource};
    let fixed = json!({
        "plugin_id": PLUGIN, "revision": 0, "active_version": VERSION,
        "active_package_sha256": "a".repeat(64), "previous_version": null,
        "previous_package_sha256": null,
        "wasi_health": {"managed":false, "state":"unhealthy", "exhausted_resource":"memory"},
    });
    let mut unknown_resource = fixed.clone();
    unknown_resource["wasi_health"]["exhausted_resource"] = json!("concurrency");
    let mut invalid_cause = fixed.clone();
    invalid_cause["wasi_health"]["state"] = json!("ready");
    let mut conflicting_type = fixed.clone();
    conflicting_type["worker_health"] = json!({"managed":false,"connection":"ready"});
    let mut unavailable = fixed.clone();
    unavailable["wasi_health"] =
        json!({"managed":false,"state":"unavailable","exhausted_resource":null});
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from([
        fixed,
        unavailable,
        unknown_resource,
        invalid_cause,
        conflicting_type,
    ])));
    let (address, task) = listen(Router::new().route(
        "/api/v1/plugins/{plugin}/runtime",
        get(move || {
            let reply = replies.lock().unwrap().pop_front().unwrap();
            async move { Json(reply) }
        }),
    ))
    .await;
    let client = PluginOperator::from_token(address, "test-launcher").unwrap();
    let runtime = client.runtime(PLUGIN).await.unwrap();
    assert!(!runtime.supports_management());
    let observed = runtime.wasi_health.unwrap();
    assert_eq!(observed.state, WasiHealthState::Unhealthy);
    assert_eq!(observed.exhausted_resource, Some(WasiResource::Memory));
    assert!(!client.runtime(PLUGIN).await.unwrap().supports_management());
    for _ in 0..3 {
        assert!(client.runtime(PLUGIN).await.is_err());
    }
    task.abort();
}

#[tokio::test]
async fn confirms_each_action_with_the_same_command_and_no_browser_headers() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let captured = calls.clone();
    let route = post(
        move |Path((plugin, action)): Path<(String, String)>,
              headers: HeaderMap,
              Json(input): Json<Value>| {
            let captured = captured.clone();
            async move {
                assert_eq!(plugin, PLUGIN);
                assert_eq!(headers[header::AUTHORIZATION], "Bearer test-launcher");
                assert!(!headers.contains_key(header::ORIGIN));
                assert!(!headers.contains_key(header::COOKIE));
                let mut reply = json!({
                    "plugin_id": plugin, "action": action, "state": "confirmation_required", "revision": 4,
                    "target_version": VERSION, "package_sha256": "a".repeat(64),
                    "confirmation_token": "b".repeat(64), "expires_at_unix_seconds": 4_102_444_800_u64,
                });
                if input.get("confirmation_token").is_some() {
                    reply["state"] = json!("applied");
                    reply["revision"] = json!(5);
                    let disabled = action == "disable";
                    reply["active_version"] = json!((!disabled).then_some(VERSION));
                    reply["active_package_sha256"] = json!((!disabled).then(|| "a".repeat(64)));
                    reply["previous_version"] = json!(disabled.then_some(VERSION));
                    reply["previous_package_sha256"] = json!(disabled.then(|| "a".repeat(64)));
                    reply.as_object_mut().unwrap().remove("confirmation_token");
                    reply
                        .as_object_mut()
                        .unwrap()
                        .remove("expires_at_unix_seconds");
                } else if action == "upgrade" {
                    reply["requires_state_migration"] = json!(true);
                }
                captured.lock().unwrap().push(input);
                (StatusCode::ACCEPTED, Json(reply))
            }
        },
    );
    let (address, task) =
        listen(Router::new().route("/api/v1/plugins/{plugin}/{action}", route)).await;
    let (other_address, other_task) = listen(Router::new()).await;
    let client = PluginOperator::from_token(address, "test-launcher").unwrap();
    let other = PluginOperator::from_token(other_address, "test-launcher").unwrap();
    for action in [
        PluginAction::Upgrade,
        PluginAction::Rollback,
        PluginAction::Disable,
    ] {
        let challenge = client
            .prepare_change(PLUGIN, action, &command())
            .await
            .unwrap();
        assert!(!format!("{challenge:?}").contains(&"b".repeat(64)));
        assert_eq!(
            challenge.requires_state_migration(),
            action == PluginAction::Upgrade
        );
        assert!(matches!(
            other.confirm_change(&challenge).await,
            Err(ClientError::Protocol(_))
        ));
        for _ in 0..2 {
            let receipt = client.confirm_change(&challenge).await.unwrap();
            assert_eq!(receipt.action, action);
            assert_eq!(receipt.revision, 5);
        }
    }
    let preview = json!({
        "request_id": "change-request", "idempotency_key": "change-key", "expected_revision": 4,
        "target_version": VERSION, "package_sha256": "a".repeat(64),
    });
    let mut confirmed = preview.clone();
    confirmed["confirmation_token"] = json!("b".repeat(64));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 9);
    for group in calls.as_chunks::<3>().0 {
        assert_eq!(
            group,
            &[preview.clone(), confirmed.clone(), confirmed.clone()]
        );
    }
    task.abort();
    other_task.abort();
}

#[tokio::test]
async fn rejects_applied_receipts_with_incomplete_or_contradictory_runtime_pins() {
    let handler = post(
        |Path(action): Path<String>, Json(input): Json<Value>| async move {
            let confirming = input.get("confirmation_token").is_some();
            let mut reply = json!({"plugin_id": PLUGIN, "action": action,
                "revision": if confirming { 5 } else { 4 },
                "target_version": VERSION, "package_sha256": "a".repeat(64),
            });
            if confirming {
                reply["state"] = json!("applied");
                reply["active_version"] = json!(VERSION);
                reply["active_package_sha256"] = json!("a".repeat(64));
                reply["previous_version"] = Value::Null;
                reply["previous_package_sha256"] = Value::Null;
                match input["request_id"].as_str().unwrap() {
                    "disable_active" => {}
                    "foreign_active" => {
                        reply["active_package_sha256"] = json!("c".repeat(64));
                    }
                    "unpaired_previous" => reply["previous_version"] = json!("1.0.0"),
                    "missing_previous" => {
                        reply.as_object_mut().unwrap().remove("previous_version");
                        reply
                            .as_object_mut()
                            .unwrap()
                            .remove("previous_package_sha256");
                    }
                    _ => unreachable!(),
                }
            } else {
                reply["state"] = json!("confirmation_required");
                reply["confirmation_token"] = json!("b".repeat(64));
                reply["expires_at_unix_seconds"] = json!(4_102_444_800_u64);
            }
            (StatusCode::ACCEPTED, Json(reply))
        },
    );
    let (address, task) =
        listen(Router::new().route("/api/v1/plugins/example.tool/{action}", handler)).await;
    let client = PluginOperator::from_token(address, "test-launcher").unwrap();
    for (action, request_id) in [
        (PluginAction::Disable, "disable_active"),
        (PluginAction::Upgrade, "foreign_active"),
        (PluginAction::Rollback, "unpaired_previous"),
        (PluginAction::Upgrade, "missing_previous"),
    ] {
        let mut command = command();
        command.request_id = request_id.into();
        let challenge = client
            .prepare_change(PLUGIN, action, &command)
            .await
            .unwrap();
        assert!(
            matches!(
                client.confirm_change(&challenge).await,
                Err(ClientError::Protocol(_) | ClientError::Decode(_))
            ),
            "invalid {request_id} receipt was accepted"
        );
    }
    task.abort();
}

#[tokio::test]
async fn rejects_mismatched_state_and_confirmation_binding() {
    let routes = Router::new()
        .route("/api/v1/plugins/{plugin}/runtime", get(|Path(plugin): Path<String>| async move {
            Json(json!({"plugin_id": plugin, "revision": 4, "active_version": VERSION,
                "active_package_sha256": null, "previous_version": null, "previous_package_sha256": null}))
        }))
        .route("/api/v1/plugins/{plugin}/upgrade", post(|| async {
            (StatusCode::ACCEPTED, Json(json!({"plugin_id": PLUGIN, "action": "upgrade",
                "state": "confirmation_required", "revision": 4, "target_version": VERSION,
                "package_sha256": "c".repeat(64), "confirmation_token": "b".repeat(64),
                "expires_at_unix_seconds": 4_102_444_800_u64})))
        }));
    let (address, task) = listen(routes).await;
    let client = PluginOperator::from_token(address, "test-launcher").unwrap();
    assert!(matches!(
        client.runtime(PLUGIN).await,
        Err(ClientError::Protocol(_))
    ));
    assert!(matches!(
        client
            .prepare_change(PLUGIN, PluginAction::Upgrade, &command())
            .await,
        Err(ClientError::Protocol(_))
    ));
    let mut invalid = command();
    invalid.package_sha256 = "C:/package.zip".into();
    assert!(matches!(
        client
            .prepare_change("missing", PluginAction::Upgrade, &invalid)
            .await,
        Err(ClientError::Protocol(_))
    ));
    assert!(matches!(
        client.runtime("../other").await,
        Err(ClientError::Protocol(_))
    ));
    task.abort();
}
