//! 将真实 Worker 进程与在途租约投影到被动状态及手动探测报告。

use super::*;

#[tokio::test]
async fn native_worker_resources_use_only_host_evidence() {
    let data = tempfile::tempdir().unwrap();
    let (zip, trust) =
        signed_fixture_version(data.path(), "3.0.0", false, "uppercase", false, false);
    let fixture_bytes = std::fs::metadata(data.path().join("fixture.exe"))
        .unwrap()
        .len();
    let package = data.path().join("resource-fixture.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data.path(), &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(zip));
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@3.0.0#{digest}"))
            .unwrap();
    let profile = Profile::default();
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
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let idle = worker_status(address).await;
    assert_eq!(idle["worker_health"]["resources"]["active_calls"], 0);
    let pending = tokio::spawn(async move { invoke(&gateway, "hold").await });
    let busy = timeout(Duration::from_secs(2), async {
        loop {
            let observed = worker_status(address).await;
            if observed["worker_health"]["resources"]["active_calls"] == 1 {
                break observed;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(busy["worker_health"]["window"]["samples"], 0);
    assert_host_resources(&busy["worker_health"]["resources"], fixture_bytes);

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
    assert_eq!(plugin["status"], "healthy");
    assert_eq!(plugin["version"], "3.0.0");
    assert_host_resources(&plugin["resources"], fixture_bytes);
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(2), async {
        loop {
            let observed = worker_status(address).await;
            if observed["worker_health"]["resources"]["active_calls"] == 0 {
                assert_eq!(observed["worker_health"]["window"]["samples"], 0);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

fn assert_host_resources(resources: &serde_json::Value, fixture_bytes: u64) {
    assert_eq!(resources["active_calls"], 1);
    assert_eq!(resources["disk_used_bytes"].as_u64(), Some(fixture_bytes));
    assert!(
        resources["cpu_millis"]
            .as_u64()
            .is_some_and(|cpu| cpu < u64::MAX)
    );
    assert!(
        resources["resident_memory_bytes"]
            .as_u64()
            .is_some_and(|rss| rss > 0)
    );
}
