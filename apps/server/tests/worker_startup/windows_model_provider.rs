use super::http::http;
use super::*;
use tokio::sync::oneshot;

#[path = "windows_runtime_provider.rs"]
mod runtime_provider;

#[tokio::test]
async fn signed_native_provider_completes_http_turn_and_persists_exact_identity() {
    let data = tempfile::tempdir().unwrap();
    let (zip, trust) = signed_fixture_version_with_policy(
        data.path(),
        "1.0.0",
        false,
        "offline_model",
        false,
        false,
        "fixed",
    );
    let package = data.path().join("provider.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data.path(), &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(&zip));
    let (candidate_zip, _) =
        signed_fixture_version(data.path(), "2.0.0", false, "offline_model", false, false);
    let candidate_package = data.path().join("provider-v2.zip");
    std::fs::write(&candidate_package, &candidate_zip).unwrap();
    install_local_plugin(data.path(), &candidate_package, &trust).unwrap();
    let binding = WorkerBinding::parse_provider(&format!("fixture.worker@1.0.0#{digest}")).unwrap();
    let profile = Profile::default();
    let service = LocalService::open_with_runtime(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        "fixture-token",
        &profile,
        trust,
        async |service| {
            service
                .attach_installed_online_worker(binding, &profile)
                .await
        },
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert!(!service.has_online_worker_provider());
    let local = service.local_addr().unwrap();
    let provider = service.verified_worker_provider().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let runner = tokio::spawn(service.serve_with_model(provider, gateway, async {
        let _ = stopped.await;
    }));
    let manage = serde_json::json!({
        "request_id": "unsupported-provider-upgrade",
        "idempotency_key": "unsupported-provider-upgrade",
        "expected_revision": 0,
        "target_version": "2.0.0",
        "package_sha256": hex::encode(Sha256::digest(candidate_zip)),
    });
    // 已安装的新版本不改变启动固定的 Provider。后续真实 Turn 仍使用原包。
    let rejection = http(
        local,
        "POST",
        "/api/v1/plugins/fixture.worker/upgrade",
        &manage.to_string(),
    )
    .await;
    assert!(
        ["HTTP/1.1 404", "HTTP/1.1 409", "HTTP/1.1 503"]
            .into_iter()
            .any(|code| rejection.starts_with(code)),
        "{rejection}"
    );
    assert!(
        http(
            local,
            "POST",
            "/api/v1/sessions",
            r#"{"session_id":"model"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    assert!(
        http(
            local,
            "POST",
            "/api/v1/sessions/model/turns",
            r#"{"request_id":"r","idempotency_key":"k","input":"hello","client_capabilities":[]}"#
        )
        .await
        .starts_with("HTTP/1.1 202")
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response = http(local, "GET", "/api/v1/sessions/model/events", "").await;
            assert!(!response.contains("TurnFailed"), "{response}");
            if response.contains("TurnCompleted") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    {
        let db =
            rusqlite::Connection::open(data.path().join("db").join("codeagent.sqlite")).unwrap();
        let pin: (String, String, String) = db
            .query_row(
                "SELECT plugin_id, plugin_version, config_digest FROM turn_text_provider_bindings",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(pin, ("fixture.worker".into(), "1.0.0".into(), digest));
        let observed: (String, String, String) = db.query_row(
            "SELECT plugin_id, plugin_version, phase FROM invocations WHERE kind = 'TextProvider'",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(
            observed,
            ("fixture.worker".into(), "1.0.0".into(), "Completed".into())
        );
        let output: String = db
            .query_row(
                "SELECT content_json FROM messages WHERE role = 'assistant'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(output.contains("hello from worker"));
        let budget: String = db
            .query_row("SELECT budget_snapshot_json FROM turns", [], |row| {
                row.get(0)
            })
            .unwrap();
        let budget: serde_json::Value = serde_json::from_str(&budget).unwrap();
        assert_eq!(budget["usage"]["input_tokens"], 2);
        assert_eq!(budget["usage"]["output_tokens"], 3);
        assert_eq!(budget["usage"]["cached_input_tokens"], 1);
        assert_eq!(budget["awaiting_usage"], false);
    }
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(8), runner)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
