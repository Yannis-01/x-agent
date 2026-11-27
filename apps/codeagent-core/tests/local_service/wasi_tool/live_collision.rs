//! 先装配 WASI 时，后接 Worker 不能占用同一插件身份或操作。

use super::*;
use core_bootstrap::WorkerBinding;
use std::io;

#[tokio::test]
async fn wasi_then_worker_rejects_collisions_before_opening_its_worker_package() {
    let data = tempfile::tempdir().unwrap();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    install(data.path(), &trust, "1.0.0", "original release");
    let pin = "0".repeat(64);
    let profile = Profile::default();
    for (worker, online) in [
        (
            WorkerBinding::parse(&format!("{ID}@1.0.0#{pin}")).unwrap(),
            false,
        ),
        (
            WorkerBinding::parse_text_tool(&format!("uppercase=other.worker@1.0.0#{pin}")).unwrap(),
            false,
        ),
        (
            WorkerBinding::parse_text_tool(&format!("uppercase=other.worker@1.0.0#{pin}")).unwrap(),
            true,
        ),
        (
            WorkerBinding::parse_provider(&format!("other.provider@1.0.0#{pin}")).unwrap(),
            false,
        ),
        (
            WorkerBinding::parse_provider(&format!("other.provider@1.0.0#{pin}")).unwrap(),
            true,
        ),
    ] {
        let result = LocalService::open_with_runtime(
            data.path(),
            loopback(),
            TOKEN,
            &profile,
            trust.clone(),
            async |service| {
                let configured = WasiTextBinding::parse("uppercase=fixture.online@1.0.0").unwrap();
                service.configure_wasi(&[configured], None).await?;
                if online {
                    service
                        .attach_installed_online_worker(worker, &profile)
                        .await
                } else {
                    service.attach_installed_worker(worker, &profile).await
                }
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
