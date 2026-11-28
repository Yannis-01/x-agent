//! 模拟主库确认后服务退出，并使用真实启动和 HTTP 重放核验结果。

use super::*;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginInstallationStore, PluginPackagePin,
};
use codeagent_plugin_session_management::storage::{
    PluginAdminAdmission, PluginAdminIntent, SqliteStore,
};
use serde_json::json;

const ID: &str = "example.offline";
const COMMAND_PATH: &str = "/api/v1/plugins/example.offline/upgrade";

#[tokio::test]
async fn plugin_admin_recovery_replays_applied_unpublished_and_unproven_outcomes() {
    for scenario in [
        "rolled-back",
        "unpublished",
        "first-unpublished",
        "unproven",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path();
        let key = SigningKey::from_bytes(&[91; 32]);
        let mut trust = TrustedKeyRing::default();
        trust
            .insert(KEY_ID, key.verifying_key().to_bytes())
            .unwrap();
        let old = install(data, "1.2.3", &trust, &key);
        let next = install(data, "2.0.0", &trust, &key);
        let inventory =
            PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default())
                .unwrap();
        let previous = if scenario == "first-unpublished" {
            inventory.initialize_activation(ID, &old, &trust).unwrap()
        } else {
            inventory
                .publish_activation(ID, None, None, Some(&old), &trust)
                .unwrap()
        };
        fs::create_dir_all(data.join("db")).unwrap();
        let database = data.join("db/codeagent.sqlite");
        let store = SqliteStore::open(&database).unwrap();
        let token = "f".repeat(64);
        let mut digest = Sha256::new();
        digest.update(b"codeagent.plugin-admin-confirmation.v1\0");
        digest.update(8_u64.to_be_bytes());
        digest.update(b"launcher");
        digest.update(token.as_bytes());
        let token_digest = format!("{:x}", digest.finalize());
        let command = PluginAdminIntent {
            action: "upgrade",
            plugin_id: ID,
            target_version: &next.version,
            package_sha256: &next.package_sha256,
            expected_revision: previous.revision,
            request_id: "lifecycle-request",
            idempotency_key: "lifecycle-recovery",
            confirmation_digest: &token_digest,
            subject_id: "launcher",
            device_id: None,
        };
        assert_eq!(
            store.begin_plugin_admin(command, || true).unwrap(),
            PluginAdminAdmission::New
        );
        if scenario == "rolled-back" {
            let applied = inventory
                .publish_activation_with_command(
                    ID,
                    Some(&previous),
                    None,
                    Some(&next),
                    &trust,
                    &command.command_digest().unwrap(),
                )
                .unwrap();
            // 自动回滚发生在切流完成与 SQLite 发布回执之间。
            inventory
                .publish_activation(ID, Some(&applied), None, Some(&old), &trust)
                .unwrap();
        } else if scenario == "unproven" {
            // 同一个新版本可能来自不同管理命令，目标和 revision 相同仍不能当作本命令成功。
            inventory
                .publish_activation_with_command(
                    ID,
                    Some(&previous),
                    None,
                    Some(&next),
                    &trust,
                    &"c".repeat(64),
                )
                .unwrap();
        }
        let expected_disk = inventory.activation(ID).unwrap();
        drop(store);
        let service = LocalService::open_with_installed_plugins(
            data,
            loopback(),
            TOKEN,
            &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
            trust,
        )
        .await
        .unwrap();
        let address = service.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let running = tokio::spawn(service.serve_until(async {
            let _ = stopped.await;
        }));
        let headers =
            format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
        let body = json!({
            "request_id": command.request_id, "idempotency_key": command.idempotency_key,
            "expected_revision": command.expected_revision, "target_version": command.target_version,
            "package_sha256": command.package_sha256, "confirmation_token": token,
        });
        let response = request(address, "POST", COMMAND_PATH, &headers, &body.to_string()).await;
        let store = SqliteStore::open(&database).unwrap();
        match scenario {
            "rolled-back" => {
                assert!(response.starts_with("HTTP/1.1 202"), "{response}");
                let body: serde_json::Value =
                    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert_eq!(body["revision"], 2);
                assert_eq!(body["active_version"], "2.0.0");
                assert!(matches!(
                    store.begin_plugin_admin(command, || false).unwrap(),
                    PluginAdminAdmission::Replay(_)
                ));
            }
            "unpublished" | "first-unpublished" => {
                assert!(response.starts_with("HTTP/1.1 503"), "{response}");
                assert_eq!(
                    store.begin_plugin_admin(command, || false).unwrap(),
                    PluginAdminAdmission::Rejected("unavailable".into())
                );
            }
            _ => {
                assert!(response.starts_with("HTTP/1.1 409"), "{response}");
                assert_eq!(
                    store.begin_plugin_admin(command, || false).unwrap(),
                    PluginAdminAdmission::InDoubt
                );
            }
        }
        assert_eq!(inventory.activation(ID).unwrap(), expected_disk);
        stop.send(()).unwrap();
        running.await.unwrap().unwrap();
    }
}

fn install(
    data: &Path,
    version: &str,
    trust: &TrustedKeyRing,
    key: &SigningKey,
) -> PluginPackagePin {
    let package = data.join(format!("fixture-{version}.zip"));
    write_signed_version(&package, version.as_bytes(), key, version, "allowlisted");
    let receipt = install_local_plugin(data, &package, trust).unwrap().receipt;
    PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    }
}
