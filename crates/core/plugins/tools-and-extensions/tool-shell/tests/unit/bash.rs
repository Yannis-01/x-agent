//! Conditional sections of the Bash description.

use super::*;

fn context() -> DescriptionContext<'static> {
    DescriptionContext {
        background_available: false,
        powershell_available: false,
        output_limit_bytes: 65_536,
        entrypoint: Some("cli"),
        embedded_search: None,
    }
}

#[test]
fn timeout_and_output_limits_come_from_the_enforced_values() {
    let text = description(context());
    assert!(text.contains("up to 600000ms / 10 minutes"));
    assert!(text.contains("time out after 120000ms (2 minutes)"));
    assert!(text.contains("Output exceeding 65536 bytes is truncated"));
}

#[test]
fn the_powershell_redirect_leads_only_when_both_tools_are_registered() {
    let with = description(DescriptionContext {
        powershell_available: true,
        ..context()
    });
    assert!(with.starts_with("This environment also provides the PowerShell tool."));
    let without = description(context());
    assert!(!without.contains("provides the PowerShell tool"));
    assert!(without.starts_with("Run a shell command"));
}

#[test]
fn the_platform_note_follows_the_embedded_search_switch() {
    let off = description(DescriptionContext {
        embedded_search: Some("0"),
        ..context()
    });
    assert!(!off.contains("## Platform"));
    let on = description(DescriptionContext {
        embedded_search: Some("1"),
        ..context()
    });
    assert!(on.contains("## Platform"));
    assert!(on.contains("put the longest alternative first"));
}

#[test]
fn the_ephemeral_cli_note_is_hidden_for_sdk_entry_points() {
    let cli = description(context());
    assert!(cli.contains("## Ephemeral CLI invocations"));
    assert!(cli.contains("--no-session-persistence"));
    for entry in ["sdk-ts", "sdk-py", "sdk-cli", "local-agent"] {
        let sdk = description(DescriptionContext {
            entrypoint: Some(entry),
            ..context()
        });
        assert!(!sdk.contains("Ephemeral CLI"), "{entry} must not see it");
    }
}
