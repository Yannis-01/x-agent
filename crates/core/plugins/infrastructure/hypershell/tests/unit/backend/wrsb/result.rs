use super::super::result::{RunResult, end_reason, outcome, split_stdout};
use sandbox_execution_contracts::EndReason;

const END: &str = r#"{"audit_log":null,"elapsed_ms":14,"event":"SandboxExited","exit_code":0,"job_id":"job-1","reason":{"kind":"exited"},"reaped":true}"#;

#[test]
fn the_last_line_is_the_end_record_and_the_rest_is_the_command_output() {
    let stdout = format!("hello\nworld\n{END}\n");
    let split = split_stdout(stdout.as_bytes());
    assert_eq!(split.command_output, b"hello\nworld\n");
    let record = split.end_record.unwrap();
    assert_eq!(record.job_id.as_deref(), Some("job-1"));
    assert_eq!(record.exit_code, Some(0));
    assert_eq!(record.elapsed_ms, Some(14));
    assert_eq!(record.reaped, Some(true));
    assert_eq!(end_reason(&record), Some(EndReason::Exited));
}

#[test]
fn a_command_without_output_leaves_only_the_record() {
    // The sandbox always puts the record on its own last line.
    let split = split_stdout(format!("{END}\n").as_bytes());
    assert!(split.command_output.is_empty());
    assert_eq!(split.end_record.unwrap().job_id.as_deref(), Some("job-1"));
}
#[test]
fn a_last_line_that_is_not_the_end_record_belongs_to_the_command() {
    let stdout = "{\"event\":\"SomethingElse\"}\n";
    let split = split_stdout(stdout.as_bytes());
    assert!(split.end_record.is_none());
    assert_eq!(split.command_output, stdout.as_bytes());
}

#[test]
fn empty_output_has_no_end_record() {
    let split = split_stdout(b"");
    assert!(split.command_output.is_empty());
    assert!(split.end_record.is_none());
}

#[test]
fn outcome_reports_the_record_and_the_caller_interruptions() {
    let record = split_stdout(format!("{END}").as_bytes()).end_record.unwrap();
    let finished = outcome(RunResult {
        exit_code: Some(0),
        stdout: b"out".to_vec(),
        stderr: b"err".to_vec(),
        end_record: Some(record),
        timed_out_by_caller: false,
        cancelled: false,
    });
    assert_eq!(finished.exit_code, Some(0));
    assert_eq!(finished.end_reason, Some(EndReason::Exited));
    assert_eq!(finished.reaped, Some(true));

    let timed_out = outcome(RunResult {
        exit_code: None,
        stdout: Vec::new(),
        stderr: Vec::new(),
        end_record: None,
        timed_out_by_caller: true,
        cancelled: false,
    });
    assert!(timed_out.timed_out);
    assert_eq!(timed_out.end_reason, Some(EndReason::Timeout));

    let cancelled = outcome(RunResult {
        exit_code: None,
        stdout: Vec::new(),
        stderr: Vec::new(),
        end_record: None,
        timed_out_by_caller: false,
        cancelled: true,
    });
    assert!(cancelled.cancelled);
    assert_eq!(cancelled.end_reason, None);
}

#[test]
fn an_output_limit_is_reported_as_truncated() {
    let record = split_stdout(
        format!(r#"{{"event":"SandboxExited","exit_code":125,"reason":{{"kind":"output_limit"}}}}"#).as_bytes(),
    )
    .end_record
    .unwrap();
    let finished = outcome(RunResult {
        exit_code: Some(125),
        stdout: Vec::new(),
        stderr: Vec::new(),
        end_record: Some(record),
        timed_out_by_caller: false,
        cancelled: false,
    });
    assert!(finished.truncated);
    assert_eq!(finished.end_reason, Some(EndReason::OutputLimit));
}