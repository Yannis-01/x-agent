use hook_management_contracts::*;
pub(super) fn decode(call: &HookInvocation, raw: HookRawOutput) -> Result<HookResult, HookError> {
    let event = call.request.hook_name.as_str();
    // Native Claude permits text context on these events, unlike the CodeAgent profile.
    if raw.exit_code == 0
        && serde_json::from_str::<serde_json::Value>(
            raw.stdout
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or(""),
        )
        .is_err()
        && matches!(
            event,
            "SessionStart"
                | "UserPromptSubmit"
                | "UserPromptExpansion"
                | "PreCompact"
                | "PostModelSwitch"
        )
    {
        return Ok(HookResult {
            succeeded: true,
            additional_context: (!raw.stdout.is_empty()).then_some(raw.stdout),
            environment_script: raw.environment_script,
            exit_code: Some(0),
            ..Default::default()
        });
    }
    let mut result = super::codeagent::decode(
        event,
        raw,
        matches!(call.definition.handler, HookHandler::Command { .. }),
    )?;
    if event == "Setup" {
        let environment = result.environment_script.take();
        result = HookResult {
            succeeded: result.succeeded,
            environment_script: environment,
            ..Default::default()
        };
    }
    result.diagnostics.push("hook.transcript_format".into());
    Ok(result)
}
