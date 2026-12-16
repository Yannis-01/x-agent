//! 健康判定只归并宿主采集的计数与状态，不自行探测。

use codeagent_plugin_runtime_diagnostics::health::{self, CheckStatus};

#[test]
fn cordis_status_requires_active_and_settled_fibers() {
    assert_eq!(health::cordis_status(0, 0, 0, 0), CheckStatus::Unavailable);
    assert_eq!(health::cordis_status(1, 0, 0, 0), CheckStatus::Healthy);
    assert_eq!(health::cordis_status(2, 1, 0, 0), CheckStatus::Degraded);
    assert_eq!(health::cordis_status(2, 0, 1, 0), CheckStatus::Degraded);
    assert_eq!(health::cordis_status(2, 0, 0, 1), CheckStatus::Degraded);
}

#[test]
fn wasi_status_degrades_only_for_missing_optional_services() {
    assert_eq!(health::wasi_status("ready", 0), CheckStatus::Healthy);
    assert_eq!(health::wasi_status("ready", 1), CheckStatus::Degraded);
    assert_eq!(
        health::wasi_status("not_selected", 0),
        CheckStatus::NotSelected
    );
    assert_eq!(health::wasi_status("starting", 0), CheckStatus::Unavailable);
}

#[test]
fn worker_status_keeps_the_more_severe_probe_result() {
    assert_eq!(
        health::worker_status(CheckStatus::Healthy, true),
        CheckStatus::Degraded
    );
    assert_eq!(
        health::worker_status(CheckStatus::Unavailable, true),
        CheckStatus::Unavailable
    );
    assert_eq!(
        health::worker_status(CheckStatus::Healthy, false),
        CheckStatus::Healthy
    );
}

#[test]
fn exit_ready_requires_healthy_local_dependencies_and_untruncated_plugins() {
    assert!(health::exit_ready(
        CheckStatus::Healthy,
        CheckStatus::Healthy,
        false,
        [
            CheckStatus::Healthy,
            CheckStatus::Degraded,
            CheckStatus::NotSelected
        ]
    ));
    assert!(!health::exit_ready(
        CheckStatus::Degraded,
        CheckStatus::Healthy,
        false,
        [CheckStatus::Healthy]
    ));
    assert!(!health::exit_ready(
        CheckStatus::Healthy,
        CheckStatus::Unavailable,
        false,
        [CheckStatus::Healthy]
    ));
    assert!(!health::exit_ready(
        CheckStatus::Healthy,
        CheckStatus::Healthy,
        true,
        [CheckStatus::Healthy]
    ));
    assert!(!health::exit_ready(
        CheckStatus::Healthy,
        CheckStatus::Healthy,
        false,
        [CheckStatus::Unavailable]
    ));
}

#[test]
fn check_status_serializes_in_snake_case() {
    assert_eq!(
        serde_json::to_value(CheckStatus::NotChecked).unwrap(),
        serde_json::json!("not_checked")
    );
}
