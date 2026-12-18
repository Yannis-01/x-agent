use super::*;

/// UT for the Windows shell selection with a usable local bash.
///
/// # Brief
/// - CodeAgent and Claude declarations with `command` select bash first.
#[test]
fn ut_default_prefers_bash_when_available() {
    for dialect in [HookDialect::CodeAgent, HookDialect::Claude] {
        assert_eq!(
            select_windows_shell(dialect, None, true, true, true),
            WindowsShellChoice::Bash
        );
    }
}

/// UT for the Windows shell selection without a usable bash.
///
/// # Brief
/// - The same declarations fall back to `commandPowershell`.
#[test]
fn ut_default_falls_back_to_powershell_without_bash() {
    for dialect in [HookDialect::CodeAgent, HookDialect::Claude] {
        assert_eq!(
            select_windows_shell(dialect, None, true, false, true),
            WindowsShellChoice::PowerShell
        );
    }
}

/// UT for explicit shell declarations.
///
/// # Brief
/// - `shell: powershell` wins even when bash exists.
/// - `shell: bash` without a usable bash is unavailable instead of silently
///   switching shells.
#[test]
fn ut_explicit_shell_wins_over_availability() {
    assert_eq!(
        select_windows_shell(HookDialect::CodeAgent, Some("powershell"), true, true, true),
        WindowsShellChoice::PowerShell
    );
    assert_eq!(
        select_windows_shell(HookDialect::CodeAgent, Some("bash"), true, false, true),
        WindowsShellChoice::Unavailable
    );
}

/// UT for the Codex dialect on Windows.
///
/// # Brief
/// - Codex keeps cmd.exe when no `commandPowershell` exists, even if bash is
///   available.
#[test]
fn ut_codex_keeps_cmd_without_powershell() {
    assert_eq!(
        select_windows_shell(HookDialect::Codex, None, true, false, false),
        WindowsShellChoice::Cmd
    );
    assert_eq!(
        select_windows_shell(HookDialect::Codex, None, true, true, false),
        WindowsShellChoice::Cmd
    );
}

/// UT for declarations without any runnable command.
///
/// # Brief
/// - Empty `command` and missing `commandPowershell` are unavailable.
#[test]
fn ut_no_command_and_no_powershell_is_unavailable() {
    assert_eq!(
        select_windows_shell(HookDialect::CodeAgent, None, false, true, false),
        WindowsShellChoice::Unavailable
    );
}

/// UT for the Windows bash probe order.
///
/// # Brief
/// - Git-bash next to `git.exe` comes first, then well-known install roots.
/// - The bare PATH bash (WSL shim) is last, so it cannot veto the probe.
#[test]
fn ut_bash_candidates_order_git_bash_before_path_shim() {
    let path = "D:\\Application\\Git\\cmd;C:\\msys64\\bin;C:\\wsl-shim";
    let exists = |candidate: &std::path::Path| -> bool {
        candidate == std::path::Path::new("D:\\Application\\Git\\cmd\\git.exe")
    };
    let env = |name: &str| -> Option<std::ffi::OsString> {
        (name == "ProgramFiles").then(|| "C:\\Program Files".into())
    };
    let candidates = bash_candidates(path.as_ref(), &exists, &env);

    let first = candidates.first().expect("git-bash candidate");
    assert!(first.starts_with("D:\\Application\\Git\\bin"));
    let program_files = candidates
        .iter()
        .position(|candidate| candidate.starts_with("C:\\Program Files"))
        .expect("install-root candidate");
    let shim = candidates
        .iter()
        .position(|candidate| candidate.starts_with("C:\\wsl-shim"))
        .expect("bare PATH candidate");
    assert!(program_files < shim);
    assert_eq!(candidates.last(), candidates.get(shim));
}

/// UT for the PowerShell call-operator prefix.
///
/// # Brief
/// - A quoted-leading installer command (`"node.exe" "hook.js"`) gains `& ` so
///   PowerShell invokes it instead of parsing a string expression.
/// - Unquoted statements and already-prefixed scripts are left untouched.
#[test]
fn ut_powershell_quoted_command_gains_call_operator() {
    assert_eq!(
        powershell_command_script("\"C:\\node.exe\" \"C:\\hook.js\"".into()),
        "& \"C:\\node.exe\" \"C:\\hook.js\""
    );
    assert_eq!(
        powershell_command_script("  'C:\\node.exe' 'C:\\hook.js'".into()),
        "& 'C:\\node.exe' 'C:\\hook.js'"
    );
    assert_eq!(
        powershell_command_script("node hook.js".into()),
        "node hook.js"
    );
    assert_eq!(
        powershell_command_script("& \"C:\\node.exe\" \"C:\\hook.js\"".into()),
        "& \"C:\\node.exe\" \"C:\\hook.js\""
    );
}
