use codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy;
use std::time::Duration;

#[test]
fn explicit_deadline_is_independent_of_transport_timeout() {
    assert_eq!(
        ApprovalDeadlinePolicy::UntilCancelled
            .expires_at(10)
            .unwrap(),
        i64::MAX as u64
    );
    assert_eq!(
        ApprovalDeadlinePolicy::ExpiresAfter(Duration::from_secs(90))
            .expires_at(10)
            .unwrap(),
        100
    );
}

#[test]
fn invalid_or_overflowing_deadline_is_rejected() {
    for duration in [
        Duration::ZERO,
        Duration::from_millis(1),
        Duration::from_secs(u64::MAX),
    ] {
        assert!(
            ApprovalDeadlinePolicy::ExpiresAfter(duration)
                .expires_at(10)
                .is_err()
        );
    }
    assert!(
        ApprovalDeadlinePolicy::ExpiresAfter(Duration::from_secs(1))
            .expires_at(i64::MAX as u64)
            .is_err()
    );
}
