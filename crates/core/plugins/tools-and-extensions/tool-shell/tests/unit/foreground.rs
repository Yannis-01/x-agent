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
        })
        .unwrap(),
    )
}
