//! Descriptor corruption is separate from known query failure and controls.
use super::*;

#[test]
fn raw_count_corruption_or_overflow_is_not_a_completed_business_result() {
    let workspace = tempfile::tempdir().unwrap();
    for raw in [
        json!({"mode":"count","files":[{"path":"a.txt","matched_lines":2}],"total_matches":1,"matched_files":1,"truncated":false}),
        json!({"mode":"count","files":[{"path":"a.txt","matched_lines":u64::MAX},{"path":"b.txt","matched_lines":1}],"total_matches":0,"matched_files":2,"truncated":false}),
        json!({"mode":"files_with_matches","paths":["a.txt","a.txt"],"truncated":false}),
        json!({"mode":"files_with_matches","paths":["a.txt","./a.txt"],"truncated":false}),
        json!({"mode":"content","lines":[{"path":"a.txt","line_number":0,"text":"hit","truncated":false}],"truncated":false}),
        json!({"mode":"error","code":"unknown_infrastructure_failure"}),
    ] {
        assert!(matches!(
            presentation::describe(&ToolRawOutput::new(
                json!({"cwd": workspace.path(), "output": raw})
            )),
            Err(ToolRuntimeError::Execution { .. })
        ));
    }
}

#[test]
fn known_input_failures_are_error_outputs_but_control_and_unknown_failures_remain_errors() {
    let workspace = tempfile::tempdir().unwrap();
    let output = presentation::body_result(
        Err(invalid("a known query input failure")),
        workspace.path(),
    )
    .unwrap();
    let ToolBodyOutput::Produced(raw) = output else {
        panic!("expected concrete raw data")
    };
    let described = presentation::describe(&raw).unwrap();
    assert!(described.is_error);
    assert!(!described.truncated);
    for error in [
        ToolRuntimeError::Cancelled,
        ToolRuntimeError::Timeout,
        ToolRuntimeError::Unavailable,
        super::super::failure("unknown execution failure"),
    ] {
        assert_eq!(
            presentation::body_result(Err(error.clone()), workspace.path()).err(),
            Some(error)
        );
    }
}
