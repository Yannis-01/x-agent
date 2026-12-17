//! 本地服务装配后当前值登记服务可用。由 `tests.rs` 经 `#[path]` 挂接。
//! 期望值来自变更 observability-current-values-p1 的 design.md「Test Design」。

use super::{LocalService, TrustedStartupPlugins};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use observability_service_contracts::services::CurrentValueRegistrationService;

/// UT for publishing the current-value service in the local service
/// # Brief
/// Open the local service in a process without OTLP export, then read the service and its statistics.
#[tokio::test]
async fn ut_local_service_publishes_current_values_without_export_meter() {
    let directory = tempfile::tempdir().unwrap();
    let mut service = LocalService::open_configured(
        directory.path(),
        "127.0.0.1:0".parse().unwrap(),
        "launcher",
        &Profile::default(),
        TrustedStartupPlugins::default(),
        async |_: &mut LocalService| Ok(()),
        |_| Ok(()),
    )
    .await
    .unwrap();
    let current_values = service
        .runtime
        .service::<CurrentValueRegistrationService>()
        .expect("current-value registration service is mounted");
    assert_eq!(0, current_values.stats().live_registrations);
    service.runtime.shutdown().await.unwrap();
}
