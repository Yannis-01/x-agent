use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginManagerPlugin, TrustedKeyRing,
};
use cordis_rs::Service;
use std::{future::Future, task::Poll};

#[tokio::test]
async fn exact_package_cancellation_waits_for_old_and_new_handles_only() {
    let registry = WasiInvocations::default();
    let pin = PluginPackagePin {
        version: "1.0.0".into(),
        package_sha256: "a".repeat(64),
    };
    let old = registry.package("plugin", &pin);
    let loaded_again = registry.package("plugin", &pin);
    let other_plugin = registry.package("unrelated", &pin);
    let upgrade = registry.package(
        "plugin",
        &PluginPackagePin {
            version: "1.1.0".into(),
            ..pin.clone()
        },
    );
    let another_digest = registry.package(
        "plugin",
        &PluginPackagePin {
            package_sha256: "b".repeat(64),
            ..pin.clone()
        },
    );
    let old_call = old.enter().unwrap();
    let new_call = loaded_again.enter().unwrap();
    let unaffected = [other_plugin, upgrade, another_digest];
    let unaffected_calls = unaffected
        .each_ref()
        .map(|package| package.enter().unwrap());

    let mut first = std::pin::pin!(loaded_again.stop());
    let mut repeat = std::pin::pin!(old.stop());
    std::future::poll_fn(|cx| {
        assert!(first.as_mut().poll(cx).is_pending());
        assert!(repeat.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    assert!(old_call.cancellation().is_cancelled());
    assert!(new_call.cancellation().is_cancelled());
    assert!(matches!(old.enter(), Err(ErrorCategory::PermissionDenied)));
    assert!(
        unaffected_calls
            .iter()
            .all(|call| !call.cancellation().is_cancelled())
    );

    drop(old_call);
    std::future::poll_fn(|cx| {
        assert!(first.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(new_call);
    first.await;
    repeat.await;
    assert!(matches!(
        registry.package("plugin", &pin).enter(),
        Err(ErrorCategory::PermissionDenied)
    ));
}

#[tokio::test]
async fn new_dispatch_uses_the_bound_manager_and_an_entered_call_can_finish() {
    let data = tempfile::tempdir().unwrap();
    let inventory = InstalledPluginInventory::open(data.path(), TrustedKeyRing::default()).unwrap();
    let mut runtime = BuiltinRuntime::new();
    let manager = runtime
        .mount_service::<_, PluginManagerService>(PluginManagerPlugin, HostCompatibility::default())
        .await
        .unwrap();
    let pin = PluginPackagePin {
        version: "1.0.0".into(),
        package_sha256: "a".repeat(64),
    };
    let fence = inventory.wasi_dispatch_fence("fixture.wasi", pin.clone(), manager);
    let entered = fence.enter().unwrap();
    assert_eq!(*fence.invocations.active.borrow(), 1);

    runtime
        .unmount(&PluginManagerService::NAME.into())
        .await
        .unwrap();
    let replacement = runtime
        .mount_service::<_, PluginManagerService>(PluginManagerPlugin, HostCompatibility::default())
        .await
        .unwrap();
    assert!(matches!(fence.enter(), Err(ErrorCategory::Unavailable)));
    assert!(!entered.cancellation().is_cancelled());
    assert_eq!(fence.check_result(), Ok(()));
    let replacement = inventory.wasi_dispatch_fence("fixture.wasi", pin, replacement);
    assert!(replacement.enter().is_ok());
    drop(entered);
    assert_eq!(*fence.invocations.active.borrow(), 0);
    runtime.shutdown().await.unwrap();
}
