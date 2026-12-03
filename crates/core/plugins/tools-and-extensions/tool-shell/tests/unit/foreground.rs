use super::*;

#[test]
fn powershell_raw_products_cannot_borrow_bash_native_exit_interpretation() {
    for command in ["grep", "robocopy"] {
        let raw = ToolRawOutput::new(
            serde_json::to_value(Output {
                preflight_unavailable: false,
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
