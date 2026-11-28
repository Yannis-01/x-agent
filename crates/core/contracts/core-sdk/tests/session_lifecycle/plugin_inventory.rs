//! 使用真实服务的签名插件清单验证 SDK 和 CLI。

use super::{TOKEN, TestService, cli};
use codeagent_plugin_extension_management::TrustedKeyRing;
use core_bootstrap::{LocalService, device_credentials::TokenScope, install_local_plugin};
use core_sdk::{Client, ClientError};
use ed25519_dalek::SigningKey;
use serde_json::json;
use std::{fs, time::Duration};

#[path = "../support/signed_plugin.rs"]
mod signed_plugin;
use signed_plugin::{KEY_ID, write_signed_fixture};

#[tokio::test]
async fn plugin_list_preserves_verified_receipts_and_redacted_rejections() {
    let directory = tempfile::tempdir().unwrap();
    let package = directory.path().join("signed.zip");
    let key = SigningKey::from_bytes(&[37; 32]);
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(KEY_ID, key.verifying_key().to_bytes())
        .unwrap();
    write_signed_fixture(&package, &key);
    let installed = install_local_plugin(directory.path(), &package, &trust).unwrap();
    let rejected = format!("plugin-{}", "0".repeat(64));
    fs::create_dir(directory.path().join("plugins").join(&rejected)).unwrap();

    let service = LocalService::open_with_installed_plugins(
        directory.path(),
        "127.0.0.1:0".parse().unwrap(),
        TOKEN,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        trust,
    )
    .await
    .unwrap();
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("plugin-reader", "local-user", "keychain://plugin-reader")
        .unwrap();
    let token = devices
        .issue_token(
            "plugin-reader",
            &[TokenScope::Read],
            Duration::from_secs(60),
        )
        .unwrap();
    let service = TestService::serve(service);
    assert!(matches!(
        Client::connect(service.address, None).await,
        Err(ClientError::Api(problem)) if problem.status == 401
    ));
    let client = Client::connect(service.address, Some(token.expose_secret()))
        .await
        .unwrap();
    let report = client.list_plugins().await.unwrap();
    assert!(report.configured);
    assert_eq!(report.verified.len(), 1);
    assert_eq!(
        serde_json::to_value(&report.verified[0].receipt).unwrap(),
        serde_json::to_value(installed.receipt).unwrap()
    );
    assert_eq!(report.verified[0].manifest.plugin_id, "example.sdk-fixture");
    assert_eq!(
        report.verified[0].manifest.details["replace_policy"],
        "disabled"
    );
    assert_eq!(report.rejected.len(), 1);
    assert_eq!(report.rejected[0].directory_key, rejected);
    assert_eq!(report.rejected[0].kind, "corrupt_installation");
    assert_eq!(
        cli(service.address, &["plugin", "list"]).await,
        serde_json::to_value(report).unwrap()
    );
    service.finish().await;
}

#[tokio::test]
async fn plugin_list_preserves_the_unconfigured_state() {
    let directory = tempfile::tempdir().unwrap();
    let service = TestService::start(directory.path()).await;
    let client = Client::connect(service.address, Some(TOKEN)).await.unwrap();
    let report = client.list_plugins().await.unwrap();
    assert_eq!(
        serde_json::to_value(report).unwrap(),
        json!({"configured": false, "verified": [], "rejected": []})
    );
    service.finish().await;
}
