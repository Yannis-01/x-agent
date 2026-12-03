//! The merged-output bound is enforced at the tool layer, including the case
//! where a lossy UTF-8 tail would otherwise exceed the byte limit.
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use codeagent_plugin_tool_shell::{BASH_TOOL_NAME, POWERSHELL_TOOL_NAME};
use tool_execution_contracts::*;

use fixture::*;

fn tool_name(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Bash => BASH_TOOL_NAME,
        ShellKind::PowerShell => POWERSHELL_TOOL_NAME,
    }
}

fn output_script(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Bash => "printf '123456789-中文'",
        ShellKind::PowerShell => "[Console]::Write('123456789-中文')",
    }
}

#[tokio::test]
async fn output_tail_is_bounded_even_when_lossy_utf8_expands_bytes() {
    for (kind, _) in shell_environment::programs() {
        // 9 ASCII bytes plus two three-byte characters = 15 bytes; limit 7
        // cuts inside the multibyte tail and must keep the tail valid UTF-8.
        let f = Fixture::with_output_limit(kind, 7).await;
        let invocation = invoke(
            &f,
            call(
                tool_name(kind),
                serde_json::json!({ "command": output_script(kind) }),
            ),
        )
        .await;
        let output = result(&invocation);
        assert!(!output.is_error, "{kind:?}: {:?}", output.content);
        let structured = output.structured.as_ref().unwrap();
        assert_eq!(structured["exit_code"], 0, "{kind:?}");
        assert!(structured["truncated"] == true, "{kind:?}: {structured}");
        let stdout = structured["stdout"].as_str().unwrap();
        assert!(
            stdout.len() <= 7,
            "{kind:?}: {stdout:?} len={}",
            stdout.len()
        );
        assert!(stdout.ends_with("中文"), "{kind:?}: {stdout:?}");
        assert!(output.truncated);
        close(f).await;
    }
}

#[tokio::test]
async fn output_limit_below_the_last_character_width_yields_empty_tail() {
    for (kind, _) in shell_environment::programs() {
        let f = Fixture::with_output_limit(kind, 1).await;
        let invocation = invoke(
            &f,
            call(
                tool_name(kind),
                serde_json::json!({ "command": output_script(kind) }),
            ),
        )
        .await;
        let output = result(&invocation);
        assert!(!output.is_error, "{kind:?}: {:?}", output.content);
        let structured = output.structured.as_ref().unwrap();
        assert_eq!(structured["exit_code"], 0, "{kind:?}");
        assert!(structured["truncated"] == true, "{kind:?}: {structured}");
        let stdout = structured["stdout"].as_str().unwrap();
        assert!(
            stdout.len() <= 1,
            "{kind:?}: {stdout:?} len={}",
            stdout.len()
        );
        assert!(output.truncated);
        close(f).await;
    }
}
