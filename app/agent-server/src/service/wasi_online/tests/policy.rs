//! 所有业务组件的装配入口首先要求活跃的 Cordis Policy。

use super::*;
use cordis_kernel::Service;

#[tokio::test]
async fn fixed_and_managed_wasi_refuse_assembly_without_cordis_policy() {
    let dir = tempfile::tempdir().unwrap();
    let mut service = LocalService::open(dir.path(), "127.0.0.1:0".parse().unwrap(), "token")
        .await
        .unwrap();
    service.runtime_profile.memory_retrieval_enabled = true;
    service.state.disable_policy();

    let text = [WasiTextBinding::parse("uppercase=fixture.text@1.0.0").unwrap()];
    let memory = WasiMemoryBinding::parse("fixture.memory@1.0.0").unwrap();
    let expected = "WASI requires an active Policy service";
    assert_eq!(
        service
            .load_wasi_text_tools(&text)
            .err()
            .unwrap()
            .to_string(),
        expected
    );
    assert_eq!(
        service.attach_wasi_memory(&memory).unwrap_err().to_string(),
        expected
    );
    assert_eq!(
        service
            .configure_wasi(&text, Some(&memory))
            .await
            .unwrap_err()
            .to_string(),
        expected
    );
}

#[tokio::test]
async fn wasi_assembly_uses_the_exact_policy_published_by_its_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let mut service = LocalService::open(dir.path(), "127.0.0.1:0".parse().unwrap(), "token")
        .await
        .unwrap();
    let live = service.runtime.service::<PolicyService>().unwrap();
    let binding = service.wasi_policy().unwrap();
    assert!(Arc::ptr_eq(&live, &binding.upgrade().unwrap()));

    service
        .runtime
        .unmount(&PolicyService::NAME.into())
        .await
        .unwrap();
    assert!(binding.upgrade().is_some_and(|policy| !policy.is_active()));
    assert!(service.wasi_policy().is_err());
    service.runtime.shutdown().await.unwrap();
}
