use super::*;

#[test]
fn powershell_raw_products_cannot_borrow_bash_native_exit_interpretation() {
    for command in ["grep", "find", "robocopy"] {
        let raw = ToolRawOutput::new(
            serde_json::to_value(Output {
                preflight_unavailable: false,
                task_id: None,
                output_file: None,
                background: false,
                exit_code: Some(1),
                signal: None,
                stdout: String::new(),
                stderr: String::new(),
                truncated: false,
                timed_out: false,
                cancelled: false,
                command_name: Some(command.into()),
                restarted_after_timeout: false,
                execution: Default::default(),
            })
            .unwrap(),
        );
        assert!(!describe_output(ShellKind::Bash, &raw).unwrap().is_error);
        assert!(
            describe_output(ShellKind::PowerShell, &raw)
                .unwrap()
                .is_error
        );
    }
}

#[test]
fn exit_one_with_command_semantics_is_not_an_error() {
    for command in ["grep", "rg", "findstr", "find", "diff", "test", "["] {
        let raw = output(command, 1);
        let result = describe_output(ShellKind::Bash, &raw).unwrap();
        assert!(!result.is_error, "{command} exit 1 should not be an error");

        let result = describe_output(ShellKind::Bash, &output(command, 2)).unwrap();
        assert!(result.is_error, "{command} exit 2 should be an error");
    }
}

#[test]
fn exit_one_of_an_unlisted_command_is_still_an_error() {
    for command in ["ls", "cargo", "git"] {
        let result = describe_output(ShellKind::Bash, &output(command, 1)).unwrap();
        assert!(result.is_error, "{command} exit 1 should be an error");
    }
}

fn output(command: &str, exit_code: i32) -> ToolRawOutput {
    ToolRawOutput::new(
        serde_json::to_value(Output {
            preflight_unavailable: false,
            task_id: None,
            output_file: None,
            background: false,
            exit_code: Some(exit_code),
            signal: None,
            stdout: String::new(),
            stderr: String::new(),
            truncated: false,
            timed_out: false,
            cancelled: false,
            command_name: Some(command.into()),
            restarted_after_timeout: false,
            execution: Default::default(),
        })
        .unwrap(),
    )
}

#[test]
fn only_pure_waiting_commands_are_excluded_from_automatic_backgrounding() {
    for command in ["sleep 30", "/bin/sleep 30", "Sleep 30", "Start-Sleep 30"] {
        assert!(is_pure_wait(command), "{command} only waits");
    }
    for command in [
        "timeout 10 npm test",
        "cargo build",
        "ping -n 30 localhost",
        "sleep 30 && echo done",
    ] {
        assert!(!is_pure_wait(command), "{command} does more than wait");
    }
}

#[test]
fn a_restart_after_timeout_is_explained_to_the_model() {
    let raw = ToolRawOutput::new(
        serde_json::to_value(Output {
            preflight_unavailable: false,
            task_id: Some("build_1".into()),
            output_file: Some(std::path::PathBuf::from("/tmp/outputs/build_1.log")),
            background: true,
            exit_code: None,
            signal: None,
            stdout: String::new(),
            stderr: String::new(),
            truncated: false,
            timed_out: false,
            cancelled: false,
            command_name: None,
            restarted_after_timeout: true,
            execution: Default::default(),
        })
        .unwrap(),
    );
    let result = describe_output(ShellKind::Bash, &raw).unwrap();
    assert!(!result.is_error);
    assert!(result.content.contains("restarted in the background"));
    assert!(result.content.contains("running from the beginning"));
    assert!(result.content.contains("/tmp/outputs/build_1.log"));
    let structured = result.structured.unwrap();
    assert_eq!(structured["status"], "background");
    assert_eq!(structured["task_id"], "build_1");
    assert_eq!(structured["output_file"], "/tmp/outputs/build_1.log");
    assert!(
        structured.get("restarted_after_timeout").is_none(),
        "the internal flag never reaches the structured result"
    );
}

#[test]
fn progress_output_is_only_what_was_added_since_the_previous_report() {
    let window = OutputWindow::default();
    window.append(b"first\n");
    let (output, _) = window.snapshot();
    assert_eq!(output, "first\n");

    let (output, full) = window.snapshot();
    assert_eq!(output, "", "a report without new output carries no delta");
    assert_eq!(full, "first\n", "the tail window is unchanged");

    window.append(b"second\n");
    let (output, full) = window.snapshot();
    assert_eq!(output, "second\n");
    assert_eq!(full, "first\nsecond\n");
}

#[test]
fn progress_output_keeps_every_byte_when_more_than_one_window_arrives_between_reports() {
    let window = OutputWindow::default();
    window.append(b"aaaa\n");
    window.append(b"bbbb\n");
    let (output, _) = window.snapshot();
    assert_eq!(output, "aaaa\nbbbb\n", "nothing is dropped between reports");
}

#[test]
fn progress_counts_lines_and_bytes_over_the_whole_output() {
    let window = OutputWindow::default();
    window.append(b"one\ntwo\n");
    window.snapshot();
    window.append(b"three\n");
    let (output, full) = window.snapshot();
    assert_eq!(output, "three\n");
    assert_eq!(full, "one\ntwo\nthree\n");
    assert_eq!(window.total_lines(), 3, "line count is cumulative");
    assert_eq!(window.total_bytes.load(Ordering::Relaxed), 14);
}

#[test]
fn progress_counts_a_line_that_is_still_unterminated() {
    let window = OutputWindow::default();
    window.append(b"partial");
    assert_eq!(window.total_lines(), 1);
    window.append(b"\nnext");
    assert_eq!(window.total_lines(), 2);
}

#[test]
fn progress_tail_window_keeps_the_last_hundred_lines() {
    let window = OutputWindow::default();
    let bulk: String = (1..=250).map(|n| format!("line-{n}\n")).collect();
    window.append(bulk.as_bytes());
    let (_, full) = window.snapshot();
    let lines: Vec<&str> = full.lines().collect();
    assert_eq!(lines.len(), 100);
    assert_eq!(lines[0], "line-151");
    assert_eq!(lines[99], "line-250");
    assert_eq!(window.total_lines(), 250);
}

#[test]
fn a_sandbox_bypass_argument_is_no_longer_part_of_the_command_tools() {
    // The sandbox decides where a command runs. The model has no argument
    // that moves a command out of it, so the old bypass name is simply unknown.
    let bypass = parse(
        ShellKind::Bash,
        true,
        &serde_json::json!({
            "command": "echo hi",
            "dangerouslyDisableSandbox": true,
        }),
    );
    assert!(matches!(bypass, Err(ToolRuntimeError::InvalidInput { .. })));
    let schema = command_schema();
    assert!(
        schema["properties"]
            .get("dangerouslyDisableSandbox")
            .is_none()
    );
    assert!(schema["additionalProperties"].eq(&serde_json::Value::Bool(false)));
}
