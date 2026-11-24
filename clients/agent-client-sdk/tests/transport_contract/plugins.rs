//! 插件清单的公开回执应与 Manifest 对应，目录诊断应保留脱敏格式。

use super::listen;
use agent_client_sdk::{Client, ClientError};
use axum::{Json, Router, routing::get};
use serde_json::{Value, json};

#[tokio::test]
async fn rejects_mismatched_receipts_and_diagnostics_containing_paths() {
    let mismatched = report_with_bad_binding();
    let path_diagnostic = json!({
        "configured": true,
        "verified": [],
        "rejected": [{"directory_key": "plugins/local-path", "kind": "invalid_package"}],
    });
    for (body, expected) in [
        (mismatched, "plugin receipt does not match its manifest"),
        (path_diagnostic, "invalid plugin inventory diagnosis"),
    ] {
        let route = get(move || {
            let body = body.clone();
            async move { Json(body) }
        });
        let (address, task) = listen(Router::new().route("/api/v1/plugins", route)).await;
        let client = Client::connect(address, None).await.unwrap();
        assert!(matches!(
            client.list_plugins().await,
            Err(ClientError::Protocol(error)) if error == expected
        ));
        task.abort();
    }
}

#[tokio::test]
async fn revocation_inventory_carries_exact_version_without_reason_or_storage_path() {
    let body = json!({
        "configured": true, "verified": [],
        "rejected": [{
            "directory_key": format!("plugin-{}", "a".repeat(64)),
            "kind": "revoked",
            "revocation": {
                "plugin_id": "fixture.tool", "version": "1.0.0",
                "package_sha256": "b".repeat(64), "revoked_at_unix_seconds": 1_700_000_000
            }
        }],
    });
    let route = get(move || {
        let body = body.clone();
        async move { Json(body) }
    });
    let (address, task) = listen(Router::new().route("/api/v1/plugins", route)).await;
    let client = Client::connect(address, None).await.unwrap();
    let report = client.list_plugins().await.unwrap();
    let revocation = report.rejected[0].revocation.as_ref().unwrap();
    assert_eq!(revocation.plugin_id, "fixture.tool");
    assert_eq!(revocation.version, "1.0.0");
    assert_eq!(revocation.package_sha256, "b".repeat(64));
    task.abort();
}

fn report_with_bad_binding() -> Value {
    let digest = "a".repeat(64);
    json!({
        "configured": true,
        "verified": [{
            "receipt": {
                "receipt_version": 1,
                "source": "local_signed_zip",
                "plugin_id": "example.one",
                "version": "1.0.0",
                "publisher_id": "example.publisher",
                "key_id": "key",
                "runtime_kind": "worker",
                "target_platforms": ["windows-x86_64"],
                "manifest_sha256": digest,
                "package_sha256": digest,
                "signature_sha256": digest,
                "artifact_sha256": digest
            },
            "manifest": {
                "manifest_version": 1,
                "plugin_id": "example.two",
                "plugin_version": "1.0.0",
                "publisher_id": "example.publisher",
                "key_id": "key",
                "runtime_kind": "worker",
                "target_platforms": ["windows-x86_64"],
                "artifact_sha256": digest
            }
        }],
        "rejected": []
    })
}
