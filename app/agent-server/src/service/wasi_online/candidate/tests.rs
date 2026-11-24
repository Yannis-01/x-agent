use super::*;

#[test]
fn closed_breaker_distinguishes_a_deferred_probe_from_a_guest_failure() {
    use WasiProbeOutcome::{Deferred, GuestFailed, Healthy};

    assert_eq!(closed_probe_result(Healthy, || true), Ok(()));
    assert_eq!(
        closed_probe_result(Healthy, || false),
        Err(PluginAdminError::Unavailable)
    );
    assert_eq!(
        closed_probe_result(GuestFailed, || unreachable!()),
        Err(PluginAdminError::Denied)
    );
    assert_eq!(
        closed_probe_result(Deferred, || unreachable!()),
        Err(PluginAdminError::Unavailable)
    );
}
