//! OTel 仪表桥接的单元测试。由 `src/current_values/bridge.rs` 经 `#[cfg(test)]` 与 `#[path]` 挂接。
//! 夹具、采集辅助与登记辅助沿用核心测试模块。
//! 期望值来自变更 observability-current-values-p1 的 design.md「Test Design」。

use crate::current_values::{
    CurrentValuesLimits,
    tests::{GAUGE_TRANSPORT, GAUGE_U64, TRANSPORT, fixed, gauge, harness, noop},
};
use observability_service_contracts::{CurrentValue, RegistrationError};
use std::sync::Arc;

/// UT for exporting the self-observation counters
/// # Brief
/// Cause one callback failure and one dimension violation, collect once and read both counters.
#[tokio::test]
async fn ut_self_observation_counters_are_exported() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _failing = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(|_| panic!("fixture panic")),
    )
    .unwrap();
    let _violating = gauge(
        &h.core,
        &h.caller,
        &GAUGE_TRANSPORT,
        &[&TRANSPORT],
        fixed(&[(CurrentValue::U64(1), &["carrier"])]),
    )
    .unwrap();
    let exported = h.collect();
    let failures = crate::current_values::tests::meter::points(&exported, "obs.subscriber.error");
    assert_eq!("{error}", failures.0);
    assert_eq!(1, failures.1.len());
    assert_eq!(1.0, failures.1[0].value);
    let violations = crate::current_values::tests::meter::points(&exported, "obs.schema.violation");
    assert_eq!("{violation}", violations.0);
    assert_eq!(1, violations.1.len());
    assert_eq!(1.0, violations.1[0].value);
}

/// UT for the callbacks the SDK keeps after retirement
/// # Brief
/// Register one gauge, retire the provider generation and collect once more.
#[tokio::test]
async fn ut_retired_generation_callbacks_are_inert_after_retirement() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    let registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(move |_| {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }),
    )
    .unwrap();
    h.provider.dispose().await.unwrap();
    assert!(!registration.is_active());
    let exported = h.collect();
    assert!(
        crate::current_values::tests::meter::points(&exported, "test.gauge.u64")
            .1
            .is_empty()
    );
    assert_eq!(0, calls.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        RegistrationError::Closed,
        gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap_err()
    );
}
