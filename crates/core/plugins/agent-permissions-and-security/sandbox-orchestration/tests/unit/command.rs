use super::*;
use std::ffi::OsString;

fn words(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

#[test]
fn the_bash_command_is_the_argument_before_the_fixed_marker() {
    let args = words(&["--noprofile", "--norc", "-c", "--", "echo hi && ls", "codeagent-shell"]);
    assert_eq!(command_of(ShellKind::Bash, &args).as_deref(), Some("echo hi && ls"));
}

#[test]
fn the_powershell_command_loses_the_encoding_preamble() {
    let script = format!("{POWERSHELL_PREAMBLE}Get-ChildItem");
    let args = words(&["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
        .into_iter()
        .chain([OsString::from(script)])
        .collect::<Vec<_>>();
    assert_eq!(command_of(ShellKind::PowerShell, &args).as_deref(), Some("Get-ChildItem"));
}

#[test]
fn a_command_without_the_preamble_is_taken_as_it_is() {
    let args = words(&["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "Get-Date"]);
    assert_eq!(command_of(ShellKind::PowerShell, &args).as_deref(), Some("Get-Date"));
}

#[test]
fn an_unexpected_shape_has_no_command() {
    assert_eq!(command_of(ShellKind::Bash, &words(&["-c", "echo hi"])), None);
    assert_eq!(command_of(ShellKind::PowerShell, &words(&["-File", "x.ps1"])), None);
}

fn spawn(output: ShellSpawnOutput) -> ShellSpawnRequest {
    ShellSpawnRequest {
        kind: ShellKind::Bash,
        program: PathBuf::from(std::env::temp_dir()).join("bash"),
        args: words(&["--noprofile", "--norc", "-c", "--", "echo hi", "codeagent-shell"]),
        cwd: std::env::temp_dir(),
        env: Default::default(),
        timeout: Some(Duration::from_secs(5)),
        output,
        cancellation: CancellationToken::new(),
        origin: Default::default(),
    }
}

#[test]
fn only_a_command_that_writes_a_file_runs_in_the_background() {
    let file = PathBuf::from(std::env::temp_dir()).join("task-output");
    assert!(launch_of(&spawn(ShellSpawnOutput::File { path: file })).is_background());
    assert!(!launch_of(&spawn(ShellSpawnOutput::Capture { max_bytes: 4096 })).is_background());
}

#[test]
fn the_request_carries_the_launch_as_it_was_offered() {
    let limits = CommandLimits {
        background_output_limit_bytes: 1024,
    };
    let request = prepare(
        launch_of(&spawn(ShellSpawnOutput::Capture { max_bytes: 4096 })),
        CommandTool::Bash,
        Default::default(),
        None,
        CancellationToken::new(),
        &limits,
    )
    .unwrap();
    let words: Vec<String> = request.argv.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
    assert_eq!(words[1..], ["--noprofile", "--norc", "-c", "--", "echo hi", "codeagent-shell"]);
    assert_eq!(request.max_output_bytes, 4096);
    assert_eq!(request.timeout, Some(Duration::from_secs(5)));
    assert!(!request.background);

    // A background command brings no output limit of its own and has no deadline.
    let file = PathBuf::from(std::env::temp_dir()).join("task-output");
    let mut background = spawn(ShellSpawnOutput::File { path: file });
    background.timeout = None;
    let request = prepare(launch_of(&background), CommandTool::PowerShell, Default::default(), None, CancellationToken::new(), &limits).unwrap();
    assert_eq!(request.max_output_bytes, 1024);
    assert_eq!(request.timeout, None);
    assert!(request.background);
}
