//! `command.rs` 的单元测试：命令在所选 shell 里的启动方式、Windows 上 bash 的探测，以及
//! 命令结果到响应的映射。

use super::*;
use std::ffi::OsString;
use std::path::PathBuf;

const COMMAND: &str = "echo ok";
/// 用例里假设的 PowerShell 路径：与机器无关，实际路径由 `local_shell` 解析。
const POWERSHELL: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";

fn outcome(exit_code: Option<i32>, stdout: &str) -> CommandOutput {
    CommandOutput {
        exit_code,
        stdout: stdout.to_owned(),
        timed_out: false,
        truncated: false,
    }
}

#[test]
fn bash_runs_the_command_with_the_c_flag() {
    assert_eq!(
        shell_invocation(COMMAND, Shell::Bash(OsString::from("bash"))),
        ShellInvocation {
            program: OsString::from("bash"),
            args: vec![OsString::from("-c"), OsString::from(COMMAND)],
        }
    );
    let found = OsString::from(r"D:\Programs\Git\bin\bash.exe");
    assert_eq!(
        shell_invocation(COMMAND, Shell::Bash(found.clone())),
        ShellInvocation {
            program: found,
            args: vec![OsString::from("-c"), OsString::from(COMMAND)],
        }
    );
}

#[test]
fn powershell_runs_the_command_without_profile_or_logo() {
    assert_eq!(
        shell_invocation(COMMAND, Shell::PowerShell(PathBuf::from(POWERSHELL))),
        ShellInvocation {
            program: OsString::from(POWERSHELL),
            args: vec![
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
                OsString::from("-Command"),
                OsString::from(COMMAND),
            ],
        }
    );
}

#[cfg(windows)]
#[test]
fn bash_discovery_prefers_git_bash_then_known_directories_then_path() {
    let path = std::env::join_paths([
        r"C:\Program Files\Git\cmd",
        r"C:\Users\u\AppData\Local\Microsoft\WindowsApps",
        r"C:\tools",
    ])
    .unwrap();
    let git = Path::new(r"C:\Program Files\Git\cmd\git.exe");

    let candidates = bash_candidates(&path, &|candidate| candidate == git, &|name| {
        (name == "ProgramFiles(x86)").then(|| OsString::from(r"C:\Program files (x86)"))
    });

    assert_eq!(
        candidates,
        [
            Path::new(r"C:\Program Files\Git\bin\bash.exe"),
            Path::new(r"C:\Program files (x86)\Git\bin\bash.exe"),
            Path::new(r"C:\cygwin64\bin\bash.exe"),
            Path::new(r"C:\cygwin\bin\bash.exe"),
            Path::new(r"C:\Program Files\Git\cmd\bash.exe"),
            Path::new(r"C:\Users\u\AppData\Local\Microsoft\WindowsApps\bash.exe"),
            Path::new(r"C:\tools\bash.exe"),
        ]
    );
}

#[cfg(windows)]
#[test]
fn the_wsl_bash_shim_is_not_usable() {
    assert!(is_wsl_shim(Path::new(
        r"C:\Users\u\AppData\Local\Microsoft\WindowsApps\bash.exe"
    )));
    assert!(is_wsl_shim(Path::new(r"C:\Windows\System32\bash.exe")));
    assert!(!is_wsl_shim(Path::new(r"D:\Programs\Git\bin\bash.exe")));
}

#[test]
fn a_zero_exit_code_returns_the_trimmed_stdout() {
    assert_eq!(
        response_for(COMMAND, Ok(outcome(Some(0), "  ok\n"))),
        StatusLineResponse {
            output: Some("ok".to_owned()),
            succeeded: true,
            command: Some(COMMAND.to_owned()),
        }
    );
}

#[test]
fn any_other_outcome_reports_failure_without_output() {
    for output in [
        outcome(Some(1), "boom"),
        outcome(None, ""),
        CommandOutput {
            timed_out: true,
            ..outcome(Some(0), "late")
        },
        CommandOutput {
            truncated: true,
            ..outcome(Some(0), "too long")
        },
    ] {
        assert_eq!(
            response_for(COMMAND, Ok(output.clone())),
            StatusLineResponse {
                output: None,
                succeeded: false,
                command: Some(COMMAND.to_owned()),
            },
            "{output:?}"
        );
    }
}

#[test]
fn a_command_that_never_started_reports_failure_without_a_command() {
    assert_eq!(
        response_for(COMMAND, Err(CommandError::NotStarted)),
        StatusLineResponse {
            output: None,
            succeeded: false,
            command: None,
        }
    );
}
