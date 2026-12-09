//! 在真实签名 Worker 调用链验证业务熔断与独立健康探测。

use super::http::{http, http_with_bearer};
use super::*;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use tokio::time::timeout;

#[path = "windows_runtime_health/dependencies.rs"]
mod dependencies;

#[path = "windows_runtime_health/resources.rs"]
mod resources;

#[tokio::test]
async fn native_worker_breaker_rejects_traffic_until_three_real_health_probes() {
    let data = tempfile::tempdir().unwrap();
    let (zip, trust) =
        signed_fixture_version(data.path(), "3.0.0", false, "uppercase", false, false);
    let package = data.path().join("health-fixture.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data.path(), &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(zip));
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@3.0.0#{digest}"))
            .unwrap();
    let profile = Profile::from_yaml(
        "test-health",
        "runtime:\n  plugin_health:\n    cooldown_seconds: 2\n",
    )
    .unwrap();
    let service = LocalService::open_with_runtime(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        "fixture-token",
        &profile,
        trust,
        async |service| service.attach_installed_worker(binding, &profile).await,
        |_| Ok(()),
    )
    .await
    .unwrap();
    let worker = service
        .verified_worker_text_tool()
        .expect("已签名工具已启动");
    let gateway = WorkerTextGateway::new(service.artifact_gateway(), Some(worker));

    let failure_started = Instant::now();
    assert!(matches!(
        invoke(&gateway, "fail once").await,
        Err(ErrorCategory::Unavailable)
    ));
    // 故障回执保留 IPC。熔断后的正常输入必须由宿主拦截。
    assert!(matches!(
        invoke(&gateway, "must not reach worker").await,
        Err(ErrorCategory::Unavailable)
    ));

    let outcome = timeout(Duration::from_secs(8), async {
        loop {
            match invoke(&gateway, "read probe accounting").await {
                Ok(TextToolOutcome::Completed(report)) => break report,
                Err(ErrorCategory::Unavailable) => {
                    tokio::time::sleep(Duration::from_millis(40)).await
                }
                other => panic!("无法观察到熔断恢复 {other:?}"),
            }
        }
    })
    .await
    .expect("通过独立探测后应恢复实际执行");
    // 进程端计数证明三次是 Health RPC，拦截请求未触达业务分支。
    assert_eq!(outcome, "probes=3;calls=2");
    assert!(failure_started.elapsed() >= Duration::from_secs(2));
    service.serve_until(async {}).await.unwrap();
}

#[tokio::test]
async fn published_profile_and_rollback_reconfigure_the_same_native_worker() {
    let data = tempfile::tempdir().unwrap();
    let (zip, trust) =
        signed_fixture_version(data.path(), "3.0.0", false, "uppercase", false, false);
    let package = data.path().join("hot-health-fixture.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data.path(), &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(zip));
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@3.0.0#{digest}"))
            .unwrap();
    let profile = Profile::from_yaml(
        "test-health",
        "runtime:\n  plugin_health:\n    cooldown_seconds: 3600\n",
    )
    .unwrap();
    let service = LocalService::open_with_runtime(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        "fixture-token",
        &profile,
        trust,
        async |service| service.attach_installed_worker(binding, &profile).await,
        |_| Ok(()),
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = WorkerTextGateway::new(
        service.artifact_gateway(),
        service.verified_worker_text_tool(),
    );
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    let initial_health = worker_status(address).await;
    assert_eq!(initial_health["active_package_sha256"], digest);
    assert_eq!(initial_health["worker_health"]["connection"], "ready");
    assert!(initial_health["worker_health"].get("last_fault").is_none());
    assert_eq!(initial_health["worker_health"]["managed"], false);
    assert_eq!(
        initial_health["worker_health"]["window"]["breaker"],
        "closed"
    );
    assert_eq!(
        initial_health["worker_health"]["window"]["window_seconds"],
        300
    );
    let untrusted = http_with_bearer(
        address,
        "GET",
        "/api/v1/plugins/fixture.worker/runtime",
        "",
        "bad-token",
    )
    .await;
    assert!(untrusted.starts_with("HTTP/1.1 401"), "{untrusted}");
    let change = serde_json::json!({
        "request_id":"fixed-upgrade", "idempotency_key":"fixed-upgrade", "expected_revision":0,
        "target_version":"4.0.0", "package_sha256": "a".repeat(64),
    });
    let write = http(
        address,
        "POST",
        "/api/v1/plugins/fixture.worker/upgrade",
        &change.to_string(),
    )
    .await;
    assert!(write.starts_with("HTTP/1.1 503"), "{write}");

    assert!(matches!(
        invoke(&gateway, "fail once").await,
        Err(ErrorCategory::Unavailable)
    ));
    assert!(matches!(
        invoke(&gateway, "must be fenced").await,
        Err(ErrorCategory::Unavailable)
    ));
    let cooling = worker_status(address).await;
    assert_eq!(cooling["active_package_sha256"], digest);
    assert_eq!(cooling["worker_health"]["connection"], "ready");
    let fault = &cooling["worker_health"]["last_fault"];
    assert_eq!(fault.as_object().unwrap().len(), 3);
    assert_eq!(fault["code"], "invocation_failed");
    assert_eq!(fault["origin"], "guest");
    assert!(fault["observed_at_unix_seconds"].as_u64().is_some());
    assert!(!cooling.to_string().contains("fixture-private"));
    let manual = json_response(
        &http(address, "POST", "/api/v1/status/health-check", "{}").await,
        200,
    );
    let checked = manual["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["plugin_id"] == "fixture.worker")
        .unwrap();
    assert_eq!(checked["source"], "probe");
    assert_eq!(checked["status"], "healthy");
    assert_eq!(&checked["last_fault"], fault);
    assert!(!manual.to_string().contains("fixture-private"));
    let window = &cooling["worker_health"]["window"];
    assert_eq!(window["breaker"], "open");
    assert_eq!(window["state"], "unhealthy");
    assert_eq!(window["samples"], 1);
    assert_eq!(window["error_rate_basis_points"], 10000);
    let initial = json_response(
        &http(address, "GET", "/api/v1/admin/profile", "").await,
        200,
    );
    let revision = initial["revision"].as_u64().unwrap();
    let updated = edit_profile(
        address,
        "update",
        revision,
        Some("runtime:\n  plugin_health:\n    cooldown_seconds: 1\n    window_seconds: 60\n"),
    )
    .await;

    let report = timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(TextToolOutcome::Completed(report)) =
                invoke(&gateway, "read probe accounting").await
            {
                break report;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    // 新探测作用于同一连接。进程计数同时证明原故障调用未丢失且拦截未派发。
    assert_eq!(report, "probes=3;calls=2");
    let recovered = worker_status(address).await;
    assert_eq!(recovered["active_package_sha256"], digest);
    assert_eq!(recovered["worker_health"]["window"]["breaker"], "closed");
    assert_eq!(recovered["worker_health"]["window"]["window_seconds"], 60);

    edit_profile(address, "rollback", updated, None).await;
    assert!(matches!(
        invoke(&gateway, "fail once").await,
        Err(ErrorCategory::Unavailable)
    ));
    tokio::time::sleep(Duration::from_millis(1_250)).await;
    assert!(matches!(
        invoke(&gateway, "still fenced after rollback").await,
        Err(ErrorCategory::Unavailable)
    ));
    let rolled_back = worker_status(address).await;
    assert_eq!(rolled_back["worker_health"]["window"]["breaker"], "open");
    assert_eq!(
        rolled_back["worker_health"]["window"]["window_seconds"],
        300
    );
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

async fn worker_status(address: std::net::SocketAddr) -> serde_json::Value {
    json_response(
        &http(address, "GET", "/api/v1/plugins/fixture.worker/runtime", "").await,
        200,
    )
}

async fn edit_profile(
    address: std::net::SocketAddr,
    action: &str,
    revision: u64,
    yaml: Option<&str>,
) -> u64 {
    let mut command = serde_json::json!({
        "request_id":format!("hot-health-{action}"), "idempotency_key":format!("hot-health-{action}"),
        "expected_revision":revision, "yaml":yaml,
    });
    let path = format!("/api/v1/admin/profile/{action}");
    let preview = json_response(
        &http(address, "POST", &path, &command.to_string()).await,
        202,
    );
    command["confirmation_token"] = preview["confirmation_token"].clone();
    json_response(
        &http(address, "POST", &path, &command.to_string()).await,
        202,
    )["revision"]
        .as_u64()
        .unwrap()
}

fn json_response(response: &str, status: u16) -> serde_json::Value {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status}")),
        "{response}"
    );
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

async fn invoke(
    gateway: &impl KernelTextGateway,
    text: &str,
) -> Result<TextToolOutcome, ErrorCategory> {
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(3),
        "local-user".into(),
    );
    context.workspace_id = Some("workspace".into());
    context.session_id = Some("session".into());
    context.turn_id = Some("turn".into());
    let call = TextToolCall {
        call_id: text.into(),
        operation: TextOperation::Uppercase,
        text: text.into(),
    };
    gateway.invoke(&call, None, context).await
}
