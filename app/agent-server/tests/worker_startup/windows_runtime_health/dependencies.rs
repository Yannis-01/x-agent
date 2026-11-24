//! 签名 Worker 缺少可选服务时仍启动并公开宿主装配降级。

use super::*;
use std::{
    io,
    sync::{Arc, Mutex},
};
use tracing::instrument::WithSubscriber;

#[derive(Clone, Default)]
struct DependencyLog(Arc<Mutex<Vec<u8>>>);

impl io::Write for DependencyLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn optional_worker_dependencies_degrade_health_without_external_probes() {
    let data = tempfile::tempdir().unwrap();
    let (zip, trust) = signed_worker_archive_with_services(
        data.path(),
        "3.0.0",
        "uppercase",
        WorkerFixtureOptions {
            exit_after_probe: false,
            streaming: false,
            omit_health: false,
            replace_policy: "allowlisted",
            state_schema: None,
        },
        "optional_services: [{ name: fixture.optional, version_range: ^1 }]\n",
    );
    let package = data.path().join("missing-optional.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data.path(), &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(zip));
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@3.0.0#{digest}"))
            .unwrap();
    let profile = Profile::default();
    let log = DependencyLog::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    let service = LocalService::open_with_runtime(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        "fixture-token",
        &profile,
        trust,
        async |service| service.attach_installed_worker(binding, &profile).await,
        |_| Ok(()),
    )
    .with_subscriber(subscriber)
    .await
    .unwrap();
    let lines = log.0.lock().unwrap().clone();
    let diagnosis = String::from_utf8(lines).unwrap();
    let diagnosis = diagnosis
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|entry| entry["target"] == "codeagent_worker_dependencies")
        .expect("缺少可选服务后应生成本机脱敏诊断");
    assert_eq!(
        diagnosis["fields"],
        serde_json::json!({
            "message": "worker_optional_dependencies_degraded",
            "role": "text_tool",
            "missing_optional_services": 1,
            "unavailable_provider_count": 1,
            "incompatible_version_count": 0,
            "affected_functions": "optional_features_unmapped",
            "recovery_condition": "compatible_host_binding_then_reassemble"
        })
    );
    let address = service.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let status = worker_status(address).await;
    assert_eq!(status["active_package_sha256"], digest);
    assert_eq!(status["worker_health"]["connection"], "ready");
    let dependencies = serde_json::json!({
        "state":"degraded",
        "bound_services":0,
        "missing_optional_services":1
    });
    assert_eq!(status["worker_health"]["dependencies"], dependencies);
    assert_eq!(status["worker_health"]["window"]["state"], "healthy");

    let manual = json_response(
        &http(address, "POST", "/api/v1/status/health-check", "{}").await,
        200,
    );
    let plugin = manual["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["plugin_id"] == "fixture.worker")
        .unwrap();
    assert_eq!(plugin["source"], "probe");
    assert_eq!(plugin["status"], "degraded");
    assert_eq!(plugin["dependencies"], dependencies);
    assert_eq!(manual["external_dependencies"], "not_checked");
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}
