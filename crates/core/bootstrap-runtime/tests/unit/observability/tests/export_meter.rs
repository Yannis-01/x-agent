//! bootstrap 导出 Meter 的发布。由 `tests.rs` 经 `#[path]` 挂接。
//! 期望值来自变更 observability-current-values-p1 的 design.md「Test Design」。

use crate::observability::{Providers, config, export_meter, publish_export_meter};
use opentelemetry::metrics::MeterProvider;

/// UT for publishing the export meter from the metrics provider
/// # Brief
/// Build the providers from a loopback endpoint configuration and publish their meter.
#[tokio::test]
async fn ut_export_meter_is_published_from_providers() {
    let providers = config::configure(
        |key| match key {
            config::ENDPOINT => Ok("http://127.0.0.1:1".to_owned()),
            _ => Err(std::env::VarError::NotPresent),
        },
        Providers::new,
    )
    .unwrap()
    .unwrap()
    .unwrap();
    publish_export_meter(&providers.metrics.meter("codeagent"));
    assert!(export_meter().is_some());
}
