//! 使用真实签名 WASI 安装验证离线撤销对启动、锁和主库投影的影响。

use super::*;
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{
    KernelTextGateway, TextToolCall, TextToolOutcome,
};
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginInstallationStore, PluginPackagePin,
};
use core_bootstrap::revoke_local_plugin;
use core_contracts::{CallContext, ErrorCategory};
use rusqlite::Connection;
use std::time::{Duration, Instant};

#[tokio::test]
async fn dispatch_fence_blocks_already_loaded_wasi_tools_after_exact_revocation() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let id = "fixture.online-revocation";
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    let install = |version| {
        let archive = data.join(format!("{version}.zip"));
        std::fs::write(
            &archive,
            signed_fixture(id, version, &["uppercase"], version),
        )
        .unwrap();
        let receipt = install_local_plugin(data, &archive, &trust)
            .unwrap()
            .receipt;
        PluginPackagePin {
            version: receipt.version,
            package_sha256: receipt.package_sha256,
        }
    };
    let old = install("1.0.0");
    let next = install("2.0.0");
    let service = LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &Profile::default(),
        trust.clone(),
    )
    .await
    .unwrap();
    let gateway = |pin: &PluginPackagePin| {
        let binding = WasiTextBinding::parse(&format!("uppercase={id}@{}", pin.version)).unwrap();
        let catalog = service.load_wasi_text_tools(&[binding]).unwrap();
        WasiTextGateway::new(service.artifact_gateway(), catalog)
    };
    let old_gateway = gateway(&old);
    let next_gateway = gateway(&next);
    let call = TextToolCall {
        call_id: "revocation-test".into(),
        operation: TextOperation::Uppercase,
        text: "fixture".into(),
    };
    let context = || {
        let mut context = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "local-user".into(),
        );
        context.workspace_id = Some("workspace-local".into());
        context.session_id = Some("session".into());
        context.turn_id = Some("turn".into());
        context
    };
    assert!(matches!(
        old_gateway.invoke(&call, None, context()).await,
        Ok(TextToolOutcome::Completed(value)) if value == "1.0.0"
    ));
    assert!(revoke_local_plugin(data, id, &old, "incident", &trust).is_err());
    // 由本机服务持有实例锁，直接写账本模拟可信事故协调器的成功持久化。
    let store =
        PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default()).unwrap();
    store
        .revoke_installed(id, &old, "incident", &trust)
        .unwrap();
    assert!(matches!(
        old_gateway.invoke(&call, None, context()).await,
        Err(ErrorCategory::PermissionDenied)
    ));
    assert!(matches!(
        next_gateway.invoke(&call, None, context()).await,
        Ok(TextToolOutcome::Completed(value)) if value == "2.0.0"
    ));
    let marker = std::fs::read_dir(data.join("plugins"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".revoked-"))
        })
        .unwrap();
    // 一旦观察到精确撤销，账本目录回退不能重新开放已发出的租约。
    std::fs::rename(&marker, data.join("removed-revocation-marker")).unwrap();
    assert!(matches!(
        old_gateway.invoke(&call, None, context()).await,
        Err(ErrorCategory::PermissionDenied)
    ));
    // 同一运行实例中新建路由也受共享锁存约束。
    let binding = WasiTextBinding::parse(&format!("uppercase={id}@{}", old.version)).unwrap();
    assert!(
        service
            .load_wasi_text_tools(std::slice::from_ref(&binding))
            .is_err()
    );
    std::fs::write(marker, b"invalid marker").unwrap();
    assert!(service.load_wasi_text_tools(&[binding]).is_err());
}

#[tokio::test]
async fn offline_revocation_does_not_create_a_database_and_reprojects_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let id = "fixture.revocable";
    let key = SigningKey::from_bytes(&[0x23; 32]);
    let mut trust = TrustedKeyRing::default();
    trust
        .insert("fixture", key.verifying_key().to_bytes())
        .unwrap();
    let install = |version| {
        let archive = data.join(format!("{version}.zip"));
        std::fs::write(
            &archive,
            signed_fixture(id, version, &["uppercase"], "fixture"),
        )
        .unwrap();
        let installed = install_local_plugin(data, &archive, &trust).unwrap();
        PluginPackagePin {
            version: installed.receipt.version,
            package_sha256: installed.receipt.package_sha256,
        }
    };
    let old = install("1.0.0");
    let next = install("2.0.0");
    let database = data.join("db/codeagent.sqlite");
    let record = revoke_local_plugin(data, id, &old, "publisher withdrew release", &trust).unwrap();
    assert!(!database.exists());
    assert_eq!(
        revoke_local_plugin(data, id, &old, "publisher withdrew release", &trust).unwrap(),
        record
    );

    for pass in 0..2 {
        let service = LocalService::open_with_installed_plugins(
            data,
            loopback(),
            TOKEN,
            &Profile::default(),
            trust.clone(),
        )
        .await
        .unwrap();
        assert!(revoke_local_plugin(data, id, &next, "service is running", &trust).is_err());
        let unavailable = WasiTextBinding::parse("uppercase=fixture.revocable@1.0.0").unwrap();
        assert!(service.load_wasi_text_tools(&[unavailable]).is_err());
        let available = WasiTextBinding::parse("uppercase=fixture.revocable@2.0.0").unwrap();
        assert!(service.load_wasi_text_tools(&[available]).is_ok());
        service.serve_until(async {}).await.unwrap();

        let sql = Connection::open(&database).unwrap();
        let facts: (i64, i64) = sql
            .query_row(
                "SELECT (SELECT count(*) FROM plugin_revocations),
                    (SELECT count(*) FROM audit_records WHERE action='plugin.revoke')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(facts, (1, 1));
        if pass == 0 {
            // 模拟回退到撤销投影缺失的主库，独立于主库的版本禁止仍有效。
            sql.execute_batch("DELETE FROM plugin_revocations; DELETE FROM audit_records WHERE action='plugin.revoke';").unwrap();
        }
    }

    // 单独回退插件目录且丢失文件证据时，已有主库事实仍阻止恢复运行授权。
    let marker = std::fs::read_dir(data.join("plugins"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".revoked-"))
        })
        .unwrap();
    std::fs::rename(marker, data.join("prior-plugin-catalog-marker")).unwrap();
    assert!(
        LocalService::open_with_installed_plugins(
            data,
            loopback(),
            TOKEN,
            &Profile::default(),
            trust,
        )
        .await
        .is_err()
    );
}
