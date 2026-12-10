use super::*;

#[test]
fn powershell_raw_products_cannot_borrow_bash_native_exit_interpretation() {
    for command in ["grep", "find", "robocopy"] {
        let raw = ToolRawOutput::new(
            serde_json::to_value(Output {
                preflight_unavailable: false,
                task_id: None,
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
        })
        .unwrap(),
    );
    let result = describe_output(ShellKind::Bash, &raw).unwrap();
    assert!(!result.is_error);
    assert!(result.content.contains("restarted in the background"));
    assert!(result.content.contains("running from the beginning"));
    let structured = result.structured.unwrap();
    assert_eq!(structured["status"], "background");
    assert_eq!(structured["task_id"], "build_1");
    assert!(
        structured.get("restarted_after_timeout").is_none(),
        "the internal flag never reaches the structured result"
    );
}
