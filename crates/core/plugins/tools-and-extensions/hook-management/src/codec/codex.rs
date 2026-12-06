use hook_management_contracts::*;
use serde_json::Value;
pub(super) fn decode(
    call: &HookInvocation,
    mut raw: HookRawOutput,
) -> Result<HookResult, HookError> {
    let event = call.request.hook_name.as_str();
    // Codex does not treat a silent exit 2 as an intentional block.
    if raw.exit_code == 2 && raw.stderr.trim().is_empty() {
        return Err(HookError::Execution("codex.empty_block_reason".into()));
    }
    if raw.exit_code == 0 {
        let text = raw
            .stdout
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("{}");
        let mut value: Value = serde_json::from_str(text)
            .map_err(|_| HookError::Execution("codex.output_schema".into()))?;
        if !value.is_object() {
            return Err(HookError::Execution("codex.output_schema".into()));
        }
        let output = value.get("hookSpecificOutput").unwrap_or(&value);
        let decision = output.get("permissionDecision").and_then(Value::as_str);
        let invalid = match event {
            "PreToolUse" => {
                value.get("continue") == Some(&Value::Bool(false))
                    || value.get("stopReason").is_some()
                    || decision == Some("ask")
                    || (decision == Some("allow") && output.get("updatedInput").is_none())
            }
            "PermissionRequest" => {
                output.get("updatedInput").is_some() || output.get("updatedPermissions").is_some()
            }
            "Stop" | "SubagentStop" => {
                value.get("decision").and_then(Value::as_str) == Some("block")
                    && value
                        .get("reason")
                        .and_then(Value::as_str)
                        .is_none_or(str::is_empty)
            }
            _ => false,
        };
        if invalid {
            return Err(HookError::Execution("codex.output_schema".into()));
        }
        if event == "PreToolUse"
            && decision == Some("allow")
            && let Some(output) = value
                .get_mut("hookSpecificOutput")
                .and_then(Value::as_object_mut)
        {
            output.remove("permissionDecision");
        }
        raw.stdout = value.to_string();
    }
    let mut result = super::codeagent::decode(
        event,
        raw,
        matches!(call.definition.handler, HookHandler::Command { .. }),
    )?;
    if event == "Interrupt" {
        let message = result.system_message.take();
        result = HookResult {
            succeeded: result.succeeded,
            system_message: message,
            ..Default::default()
        };
    }
    result.environment_script = None;
    Ok(result)
}
