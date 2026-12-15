use super::*;
use crate::service::scheduler_plugin::DrainError;

#[test]
fn scheduler_timeout_has_a_distinct_terminal_result() {
    let error = phase_error(LifecyclePhase::Drain, DrainError::TimedOut.into());
    assert_eq!(outcome(&error), ShutdownError::DrainTimedOut);
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(error.to_string().contains("Turn drain did not finish"));
}

#[test]
fn ordinary_errors_keep_the_phase_that_failed() {
    for phase in [
        LifecyclePhase::Drain,
        LifecyclePhase::FinalizeStorage,
        LifecyclePhase::Retire,
        LifecyclePhase::ReleaseInstance,
    ] {
        let error = phase_error(phase, io::Error::other("fixture failure"));
        assert_eq!(outcome(&error), ShutdownError::Failed(phase));
        assert!(error.to_string().contains("fixture failure"));
    }
    let error = phase_error(
        LifecyclePhase::FinalizeStorage,
        io::ErrorKind::TimedOut.into(),
    );
    assert_eq!(
        outcome(&error),
        ShutdownError::Failed(LifecyclePhase::FinalizeStorage)
    );
}
