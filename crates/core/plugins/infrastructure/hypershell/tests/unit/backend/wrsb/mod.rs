use super::*;
use sandbox_execution_contracts::Mode;

#[test]
fn the_mode_unavailable_exit_code_means_the_command_never_started() {
    let error = classify(
        Some(EXIT_MODE_UNAVAILABLE),
        Vec::new(),
        b"wrsb: ...".to_vec(),
    )
    .unwrap_err();
    assert_eq!(error, SandboxStartError::ModeUnavailable(Mode::Elevated));
}

#[test]
fn the_same_exit_code_with_a_run_end_record_belongs_to_the_command() {
    // The command itself exited with 130; the sandbox still wrote its record.
    let stdout =
        b"{\"event\":\"SandboxExited\",\"exit_code\":130,\"reason\":{\"kind\":\"exited\"}}\n"
            .to_vec();
    let outcome = classify(Some(EXIT_MODE_UNAVAILABLE), stdout, Vec::new()).unwrap();
    assert_eq!(outcome.exit_code, Some(130));
}

#[test]
fn a_rejected_request_is_still_reported_as_rejected() {
    let error = classify(Some(EXIT_REJECTED), Vec::new(), Vec::new()).unwrap_err();
    assert!(matches!(error, SandboxStartError::Rejected(_)));
}
