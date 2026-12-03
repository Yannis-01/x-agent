#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use codeagent_plugin_tool_shell::POWERSHELL_TOOL_NAME;
use tool_execution_contracts::*;

use fixture::*;

#[cfg(windows)]
#[tokio::test]
async fn powershell_runs_foreground_script_and_merges_output() {
    let f = Fixture::configured(
        ShellKind::PowerShell,
        |_, _| {},
        Some(PreToolDecision::Allow),
    )
    .await;
    let invocation = invoke(
        &f,
        call(
            POWERSHELL_TOOL_NAME,
            serde_json::json!({
                "command": "Write-Output 'out:'; [Console]::Error.Write('err'); exit 3",
            }),
        ),
    )
    .await;
    let output = result(&invocation);
    assert!(output.is_error);
    let structured = output.structured.as_ref().unwrap();
    assert_eq!(structured["exit_code"], 3);
    assert_eq!(structured["stdout"], "out:\r\nerr");
    assert_eq!(structured["stderr"], "");
    assert!(output.content.ends_with("Exit code 3"));
    close(f).await;
}

#[cfg(windows)]
#[tokio::test]
async fn powershell_runs_in_trusted_cwd() {
    let f = Fixture::configured(
        ShellKind::PowerShell,
        |_, _| {},
        Some(PreToolDecision::Allow),
    )
    .await;
    let invocation = invoke(
        &f,
        call(
            POWERSHELL_TOOL_NAME,
            serde_json::json!({"command": "(Get-Location).Path"}),
        ),
    )
    .await;
    let output = result(&invocation);
    assert!(!output.is_error);
    assert_eq!(
        output.structured.as_ref().unwrap()["stdout"]
            .as_str()
            .unwrap()
            .trim(),
        f.root.path().to_string_lossy()
    );
    close(f).await;
}

#[cfg(windows)]
#[tokio::test]
async fn powershell_before_policy_deny_blocks_native_execution() {
    let f = Fixture::configured(
        ShellKind::PowerShell,
        |_, _| {},
        Some(PreToolDecision::Deny {
            reason: "blocked".into(),
        }),
    )
    .await;
    let invocation = invoke(
        &f,
        call(
            POWERSHELL_TOOL_NAME,
            serde_json::json!({"command": "Set-Content -Path leaked.txt -Value x"}),
        ),
    )
    .await;
    assert!(matches!(
        invocation.outcome(),
        Ok(ToolOutcome::Denied { .. })
    ));
    assert!(!f.root.path().join("leaked.txt").exists());
    close(f).await;
}

#[cfg(windows)]
#[tokio::test]
async fn powershell_missing_required_policy_is_unavailable() {
    let f = Fixture::missing_policy_for(ShellKind::PowerShell).await;
    let invocation = invoke(
        &f,
        call(
            POWERSHELL_TOOL_NAME,
            serde_json::json!({"command": "Write-Output x"}),
        ),
    )
    .await;
    assert!(matches!(
        invocation.outcome(),
        Err(ToolRuntimeError::Unavailable)
    ));
    close(f).await;
}

#[cfg(not(windows))]
#[tokio::test]
async fn powershell_without_pwsh_is_unavailable_and_with_pwsh_it_runs() {
    let Some(powershell) = shell_environment::programs()
        .into_iter()
        .find(|(kind, _)| *kind == ShellKind::PowerShell)
    else {
        let f = Fixture::configured(
            ShellKind::PowerShell,
            |_, _| {},
            Some(PreToolDecision::Allow),
        )
        .await;
        let invocation = invoke(
            &f,
            call(
                POWERSHELL_TOOL_NAME,
                serde_json::json!({"command": "Write-Output x"}),
            ),
        )
        .await;
        // The outcome is a materialized "unavailable" product, not a Bash result.
        let output = result(&invocation);
        assert_eq!(
            output.structured.as_ref().unwrap()["status"],
            "preflight_unavailable"
        );
        close(f).await;
        return;
    };
    let f = Fixture::configured(
        ShellKind::PowerShell,
        |_, config| {
            config.shell.powershell = Some(powershell.1);
        },
        Some(PreToolDecision::Allow),
    )
    .await;
    let invocation = invoke(
        &f,
        call(
            POWERSHELL_TOOL_NAME,
            serde_json::json!({"command": "Write-Output 'pwsh:'"}),
        ),
    )
    .await;
    let output = result(&invocation);
    assert!(!output.is_error, "{:?}", output.content);
    assert_eq!(output.structured.as_ref().unwrap()["stdout"], "pwsh:");
    close(f).await;
}
