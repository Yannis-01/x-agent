//! 先装配 Worker 时，后接 WASI 不能占用同一插件身份或操作。

use super::*;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use core_bootstrap::{WasiMemoryBinding, WasiTextBinding};
use std::io;

#[path = "collision/signed.rs"]
mod signed;

#[tokio::test]
async fn worker_then_wasi_rejects_both_collisions_before_reading_wasi_packages() {
    let data = tempfile::tempdir().unwrap();
    let (digest, trust) = install(data.path(), "1.0.0");
    let profile = Profile::default();
    for (online, configured) in [
        (false, "uppercase=other.wasi@1.0.0"),
        (false, "count_characters=fixture.worker@1.0.0"),
        (true, "uppercase=other.wasi@1.0.0"),
        (true, "count_characters=fixture.worker@1.0.0"),
    ] {
        let binding =
            WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@1.0.0#{digest}"))
                .unwrap();
        let result = LocalService::open_with_runtime(
            data.path(),
            "127.0.0.1:0".parse().unwrap(),
            LAUNCHER,
            &profile,
            trust.clone(),
            async |service| {
                if online {
                    service
                        .attach_installed_online_worker(binding, &profile)
                        .await?;
                } else {
                    service.attach_installed_worker(binding, &profile).await?;
                }
                service
                    .configure_wasi(&[WasiTextBinding::parse(configured).unwrap()], None)
                    .await
            },
            |_| panic!("角色冲突不能发布就绪状态或启动凭据"),
        )
        .await;
        let error = result.err().expect("expected startup conflict");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert!(
            error.to_string().contains("conflicting WASI and Worker"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn native_provider_then_wasi_memory_is_rejected_during_startup() {
    let data = tempfile::tempdir().unwrap();
    let (archive, trust) =
        signed_fixture_version(data.path(), "2.0.0", false, "offline_model", false, false);
    let package = data.path().join("provider.zip");
    std::fs::write(&package, &archive).unwrap();
    install_local_plugin(data.path(), &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(archive));
    let profile =
        Profile::from_yaml("memory", "runtime:\n  memory_retrieval_enabled: true\n").unwrap();
    for online in [false, true] {
        let binding =
            WorkerBinding::parse_provider(&format!("fixture.worker@2.0.0#{digest}")).unwrap();
        let result = LocalService::open_with_runtime(
            data.path(),
            "127.0.0.1:0".parse().unwrap(),
            LAUNCHER,
            &profile,
            trust.clone(),
            async |service| {
                if online {
                    service
                        .attach_installed_online_worker(binding, &profile)
                        .await?;
                } else {
                    service.attach_installed_worker(binding, &profile).await?;
                }
                let memory = WasiMemoryBinding::parse("other.wasi@1.0.0").unwrap();
                service.configure_wasi(&[], Some(&memory)).await
            },
            |_| panic!("Provider 与 WASI 冲突不能发布就绪状态"),
        )
        .await;
        let error = result.err().expect("expected startup conflict");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert!(
            error.to_string().contains("conflicting WASI and Worker"),
            "{error}"
        );
    }
}
