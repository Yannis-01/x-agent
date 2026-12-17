//! The PowerShell description follows the selected interpreter.

use super::*;

#[test]
fn the_edition_is_inferred_from_the_binary_name_without_spawning() {
    assert_eq!(
        PowerShellEdition::from_executable(std::ffi::OsStr::new(
            r"C:\Program Files\PowerShell\7\pwsh.exe"
        )),
        PowerShellEdition::Core
    );
    assert_eq!(
        PowerShellEdition::from_executable(std::ffi::OsStr::new(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        )),
        PowerShellEdition::Desktop
    );
    assert_eq!(
        PowerShellEdition::from_executable(std::ffi::OsStr::new("custom-shell")),
        PowerShellEdition::Unknown
    );
}

#[test]
fn each_edition_gets_its_own_syntax_guidance() {
    let core = description(PowerShellEdition::Core, 65_536);
    assert!(core.contains("PowerShell edition: PowerShell 7+ (pwsh)"));
    assert!(core.contains("`&&` and `||` ARE available"));

    let desktop = description(PowerShellEdition::Desktop, 65_536);
    assert!(desktop.contains("PowerShell edition: Windows PowerShell 5.1"));
    assert!(desktop.contains("`&&` and `||` are NOT available"));
    assert!(desktop.contains("-Encoding utf8"));

    let unknown = description(PowerShellEdition::Unknown, 65_536);
    assert!(unknown.contains("PowerShell edition: unknown"));
    assert!(unknown.contains("assume 5.1 for compatibility"));
}

#[test]
fn the_output_limit_is_the_one_the_executor_enforces() {
    let text = description(PowerShellEdition::Core, 32_768);
    assert!(text.contains("Output exceeding 32768 bytes is truncated"));
    assert!(text.contains("up to 600000ms / 10 minutes"));
}
