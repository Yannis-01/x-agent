//! 验证生产选路及管理命令保留原 Cordis 管理代次。

use super::*;
use crate::{
    install_local_plugin,
    service::plugin_admin_runtime::{
        PluginAdminAction, PluginAdminAdapter, PluginAdminCommand, PluginAdminError,
    },
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginManagerPlugin, TrustedKeyRing,
};
use cordis_rs::Service;
use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha256};

use crate::tests::wasi_component;

#[tokio::test]
async fn replaced_manager_cannot_reopen_online_routes_or_management_handles() {
    const ID: &str = "fixture.manager";
    let dir = tempfile::tempdir().unwrap();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    let package = wasi_component::signed_configured_wasi_fixture(
        ID,
        "1.0.0",
        "tool",
        &["uppercase"],
        "verified",
        "allowlisted",
        ("", &[], ""),
    );
    let path = dir.path().join("signed.zip");
    std::fs::write(&path, &package).unwrap();
    install_local_plugin(dir.path(), &path, &trust).unwrap();
    let mut service = LocalService::open_with_installed_plugins(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        "token",
        &Profile::default(),
        trust,
    )
    .await
    .unwrap();
    let binding = WasiTextBinding::parse("uppercase=fixture.manager@1.0.0").unwrap();
    service.configure_wasi(&[binding], None).await.unwrap();
    let online = service.wasi_online.as_ref().unwrap();
    let admin = &online.admins()[0];
    let command = PluginAdminCommand {
        plugin_id: ID.into(),
        action: PluginAdminAction::Disable,
        expected_revision: 0,
        target_version: "1.0.0".into(),
        package_sha256: hex::encode(Sha256::digest(package)),
        command_digest: "ab".repeat(32),
    };
    assert!(
        online
            .active()
            .tools
            .operations()
            .any(|operation| operation == TextOperation::Uppercase)
    );
    assert!(admin.preview_plugin_admin(&command).await.is_ok());

    service
        .runtime
        .unmount(&PluginManagerService::NAME.into())
        .await
        .unwrap();
    service
        .runtime
        .mount_service::<_, PluginManagerService>(PluginManagerPlugin, HostCompatibility::default())
        .await
        .unwrap();
    assert!(!online.manager_available());
    assert!(online.active().tools.operations().next().is_none());
    assert!(online.candidates().is_empty());
    assert_eq!(
        admin.preview_plugin_admin(&command).await,
        Err(PluginAdminError::Unavailable)
    );
    assert_eq!(
        admin.prepare_plugin_admin_baseline(&command, true).await,
        Err(PluginAdminError::Unavailable)
    );
    assert_eq!(
        admin.apply_plugin_admin(command).await,
        Err(PluginAdminError::Unavailable)
    );
    assert!(
        service
            .plugin_inventory
            .as_ref()
            .unwrap()
            .activation(ID)
            .unwrap()
            .is_none()
    );
    service.runtime.shutdown().await.unwrap();
}
