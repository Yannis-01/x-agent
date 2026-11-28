//! 验证真实 CLI 使用服务级主动检查和正确凭据，保持插件状态读取独立。

use axum::{
    Json, Router,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{net::TcpListener, task::JoinHandle};

#[derive(Default)]
struct Fixture {
    requests: Mutex<Vec<&'static str>>,
    truncated: AtomicBool,
}

impl Fixture {
    async fn listen(self: &Arc<Self>, advertised: bool) -> (SocketAddr, JoinHandle<()>) {
        let probes = self.clone();
        let passive = self.clone();
        let router = Router::new()
            .route("/api/v1/capabilities", get(move || async move {
                let features = if advertised { vec!["manual_health_check"] } else { Vec::new() };
                Json(json!({"protocol_version":"codeagent.v1","transports":["http"],"features":features}))
            }))
            .route("/api/v1/status/health-check", post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let probes = probes.clone();
                async move {
                probes.requests.lock().unwrap().push("check");
                assert_eq!(body, json!({}));
                if headers[header::AUTHORIZATION] != "Bearer ordinary-write" {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({"code":"permission_denied","message":"write scope required","retryable":false})),
                    ).into_response();
                }
                Json(json!({
                    "process":"healthy","cordis":"healthy","sqlite":"timed_out","external_dependencies":"not_checked",
                    "plugins":[
                        {"plugin_id":"fixture.probe","version":"1.0.0","source":"probe","status":"healthy"},
                        {"plugin_id":"fixture.observed","version":"2.0.0","source":"observation","status":"degraded",
                            "resources":{"active_calls":0,"disk_used_bytes":2048},
                            "dependencies":{"state":"degraded","bound_services":1,"missing_optional_services":2},
                            "last_fault":{"code":"health_degraded","origin":"guest","observed_at_unix_seconds":1700000000}},
                    ],
                    "plugins_truncated":probes.truncated.load(Ordering::Relaxed),
                })).into_response()
                }
            }))
            .route("/api/v1/plugins/{id}/runtime", get(move |Path(id): Path<String>, headers: HeaderMap| {
                let passive = passive.clone();
                async move {
                assert_eq!(id, "fixture.probe");
                assert_eq!(headers[header::AUTHORIZATION], "Bearer ordinary-write");
                passive.requests.lock().unwrap().push("status");
                Json(json!({
                    "plugin_id":id,"revision":4,"active_version":"1.0.0",
                    "active_package_sha256":"a".repeat(64),"previous_version":null,"previous_package_sha256":null,
                    "worker_health":{"managed":true,"connection":"ready",
                        "resources":{"resident_memory_bytes":4096,"cpu_millis":0},
                        "dependencies":{"state":"satisfied","bound_services":0,"missing_optional_services":0},
                        "last_fault":{"code":"invocation_timeout","origin":"host","observed_at_unix_seconds":1700000001}},
                }))
                }
            }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (address, task)
    }
}

#[tokio::test]
async fn cli_reports_the_full_check_or_filters_its_result_without_changing_status() {
    let fixture = Arc::new(Fixture::default());
    let (address, server) = fixture.listen(true).await;

    let report =
        successful_json(run_cli(address, "ordinary-write", &["server", "health-check"]).await);
    assert_eq!(report["sqlite"], "timed_out");
    assert_eq!(report["plugins"].as_array().unwrap().len(), 2);
    assert!(report["plugins"][0].get("resources").is_none());
    assert!(report["plugins"][0].get("dependencies").is_none());
    assert!(report["plugins"][0].get("last_fault").is_none());
    assert_eq!(
        report["plugins"][1]["resources"],
        json!({"active_calls":0,"disk_used_bytes":2048})
    );
    assert_eq!(
        report["plugins"][1]["dependencies"],
        json!({
            "state":"degraded", "bound_services":1,"missing_optional_services":2,
        })
    );
    assert_eq!(
        report["plugins"][1]["last_fault"],
        json!({
            "code":"health_degraded","origin":"guest","observed_at_unix_seconds":1700000000,
        })
    );

    let filtered = successful_json(
        run_cli(
            address,
            "ordinary-write",
            &["plugin", "health", "fixture.observed"],
        )
        .await,
    );
    assert_eq!(filtered["scope"], "service");
    assert_eq!(filtered["plugins_truncated"], false);
    assert_eq!(
        filtered["plugin"],
        json!({
            "plugin_id":"fixture.observed","version":"2.0.0","source":"observation","status":"degraded",
            "resources":{"active_calls":0,"disk_used_bytes":2048},
            "dependencies":{"state":"degraded","bound_services":1,"missing_optional_services":2},
            "last_fault":{"code":"health_degraded","origin":"guest","observed_at_unix_seconds":1700000000},
        })
    );

    let status = successful_json(
        run_cli(
            address,
            "ordinary-write",
            &["plugin", "status", "fixture.probe"],
        )
        .await,
    );
    assert_eq!(status["revision"], 4);
    assert_eq!(status["active_version"], "1.0.0");
    assert_eq!(
        status["worker_health"]["resources"],
        json!({"resident_memory_bytes":4096,"cpu_millis":0})
    );
    assert_eq!(
        status["worker_health"]["dependencies"],
        json!({
            "state":"satisfied", "bound_services":0,"missing_optional_services":0,
        })
    );
    assert_eq!(
        status["worker_health"]["last_fault"],
        json!({
            "code":"invocation_timeout","origin":"host","observed_at_unix_seconds":1700000001,
        })
    );
    assert_eq!(
        *fixture.requests.lock().unwrap(),
        ["check", "check", "status"]
    );
    server.abort();
}

#[tokio::test]
async fn cli_distinguishes_absent_and_truncated_health_results_and_respects_permissions() {
    let fixture = Arc::new(Fixture::default());
    let (address, server) = fixture.listen(true).await;
    let requested = ["plugin", "health", "missing/../plugin"];
    let missing = run_cli(address, "ordinary-write", &requested).await;
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("未返回指定插件"));

    fixture.truncated.store(true, Ordering::Relaxed);
    let truncated = run_cli(address, "ordinary-write", &requested).await;
    assert!(!truncated.status.success());
    assert!(truncated.stdout.is_empty());
    assert!(String::from_utf8_lossy(&truncated.stderr).contains("截断"));

    let denied = run_cli(address, "read-only", &["server", "health-check"]).await;
    assert!(!denied.status.success());
    assert!(denied.stdout.is_empty());
    assert_eq!(
        *fixture.requests.lock().unwrap(),
        ["check", "check", "check"]
    );
    server.abort();
}

#[tokio::test]
async fn cli_does_not_probe_when_the_server_does_not_advertise_manual_health() {
    let fixture = Arc::new(Fixture::default());
    let (address, server) = fixture.listen(false).await;
    let unsupported = run_cli(address, "ordinary-write", &["server", "health-check"]).await;
    assert!(!unsupported.status.success());
    assert!(unsupported.stdout.is_empty());
    assert!(fixture.requests.lock().unwrap().is_empty());
    server.abort();
}

async fn run_cli(address: SocketAddr, token: &'static str, args: &[&'static str]) -> Output {
    let args = args.to_vec();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(args)
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", token)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

fn successful_json(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
