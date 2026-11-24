use super::*;

#[test]
fn a_started_guest_timeout_from_a_retired_policy_is_not_a_guest_failure() {
    assert!(matches!(
        WasiCallError::probe_timeout(true, false),
        WasiCallError::Deferred(ErrorCategory::Unavailable)
    ));
    assert!(matches!(
        WasiCallError::probe_timeout(true, true),
        WasiCallError::Guest(ErrorCategory::Timeout)
    ));
    assert!(matches!(
        WasiCallError::probe_timeout(false, true),
        WasiCallError::Deferred(ErrorCategory::Timeout)
    ));
}
