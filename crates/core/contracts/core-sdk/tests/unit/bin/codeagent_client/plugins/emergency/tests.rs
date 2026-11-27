//! 在真实回环服务验证托管应急凭据，只注入系统凭据的读写边界。

use super::*;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginInstallationStore, TrustedKeyRing,
};
use core_bootstrap::{LocalService, device_credentials::TokenScope, install_local_plugin};
use ed25519_dalek::SigningKey;
use std::{io, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

#[path = "../../../../../support/signed_plugin.rs"]
mod signed_plugin;
use signed_plugin::{KEY_ID, write_signed_fixture};

const LAUNCHER: &str = "fixture-native-launcher";

#[tokio::test]
async fn managed_emergency_uses_only_its_scoped_credential_and_never_replaces_an_explicit_token() {
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path();
    let archive = data.join("fixture.zip");
    let key = SigningKey::from_bytes(&[37; 32]);
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(KEY_ID, key.verifying_key().to_bytes())
        .unwrap();
    write_signed_fixture(&archive, &key);
    let installed = install_local_plugin(data, &archive, &trust)
        .unwrap()
        .receipt;
    let service = LocalService::open_with_installed_plugins(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        trust,
    )
    .await
    .unwrap();
    let scopes = service.device_credentials().unwrap();
    let issue = |id, scope| {
        scopes.register_device(id, "local-user", "fixture").unwrap();
        scopes
            .issue_token(id, &[scope], Duration::from_secs(60))
            .unwrap()
    };
    let ordinary_plugin = issue("fixture-plugin-operator", TokenScope::PluginManage);
    let profile = issue("fixture-profile-operator", TokenScope::ProfileManage);
    let address = service.local_addr().unwrap();
    let (published, mut credential) = mpsc::unbounded_channel();
    let service =
        service.with_managed_plugin_emergency_credentials(move |address, token, expires| {
            published
                .send((address, Zeroizing::new(token.to_owned()), expires))
                .map_err(|_| io::Error::other("测试发布端已关闭"))
        });
    let (stop, stopped) = oneshot::channel();
    let serving = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let (bound, scoped, expiry) = timeout(Duration::from_secs(4), credential.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bound, address);
    assert!(expiry > 0);

    let args = [
        installed.plugin_id.as_str(),
        installed.version.as_str(),
        installed.package_sha256.as_str(),
        "--reason",
        "fixture incident",
        "--confirm",
    ];
    let expect_no_fallback = |_| -> Result<PluginEmergencyOperator, ClientError> {
        panic!("提供显式令牌后不能读取托管凭据")
    };
    for token in [
        "invalid-explicit",
        "",
        ordinary_plugin.expose_secret(),
        profile.expose_secret(),
    ] {
        assert!(
            run_with_credentials(
                address,
                &args,
                || Ok(Zeroizing::new(token.into())),
                expect_no_fallback,
            )
            .await
            .is_err()
        );
    }
    let store =
        PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default()).unwrap();
    assert!(store.list_revocations().unwrap().is_empty());
    let denied = match core_sdk::Client::connect(address, Some(&scoped)).await {
        Ok(client) => client
            .list_plugins()
            .await
            .expect_err("应急凭据不能查询插件目录"),
        Err(error) => error,
    };
    assert!(matches!(denied, ClientError::Api(problem) if matches!(problem.status, 401 | 403)));

    run_with_credentials(
        address,
        &args,
        || Err(env::VarError::NotPresent),
        |requested| {
            assert_eq!(requested, bound);
            PluginEmergencyOperator::from_launcher_token(requested, &scoped)
        },
    )
    .await
    .unwrap();
    let first = store.list_revocations().unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].receipt, installed);

    run_with_credentials(
        address,
        &args,
        || Ok(Zeroizing::new(LAUNCHER.into())),
        expect_no_fallback,
    )
    .await
    .unwrap();
    assert_eq!(store.list_revocations().unwrap(), first);
    stop.send(()).unwrap();
    serving.await.unwrap().unwrap();
}
