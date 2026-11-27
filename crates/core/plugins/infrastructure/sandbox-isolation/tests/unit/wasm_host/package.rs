//! 验证健康窗口只在同一精确签名版本的宿主句柄间共享。

use super::*;
use codeagent_plugin_extension_management::RuntimeBreakerState;

#[test]
fn reloaded_pin_retains_the_window_and_other_version_remains_available() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let now = Instant::now();
    let policy = RuntimeHealthPolicy::default();
    host.configure_wasi_health(policy, now).unwrap();
    let v1 = PluginIdentity::new("fixture", "1.0.0");
    let v2 = PluginIdentity::new("fixture", "2.0.0");
    let first = host.package_budgets.get_wasi(&v1, "exact-v1").unwrap();
    let original = first.wasi_health().unwrap();
    original.admit_call(now).unwrap().record(now, true);
    let reopened = host.package_budgets.get_wasi(&v1, "exact-v1").unwrap();
    let next = host.package_budgets.get_wasi(&v2, "exact-v2").unwrap();
    assert!(std::ptr::eq(original, reopened.wasi_health().unwrap()));
    assert!(matches!(
        host.package_budgets.get_wasi(&v1, "another-digest"),
        Err(HostError::PackageVersionConflict)
    ));
    assert!(reopened.wasi_health().unwrap().admit_call(now).is_none());
    assert!(next.wasi_health().unwrap().admit_call(now).is_some());

    let modified = now + Duration::from_secs(2);
    host.configure_wasi_health(
        RuntimeHealthPolicy {
            cooldown: Duration::from_secs(1),
            ..policy
        },
        modified,
    )
    .unwrap();
    assert!(original.admit_probe(modified).is_some());
    assert_eq!(original.report(modified).unwrap().samples, 1);
    assert_eq!(
        next.wasi_health()
            .unwrap()
            .report(modified)
            .unwrap()
            .breaker,
        RuntimeBreakerState::Closed
    );
}
