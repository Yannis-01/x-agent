use hook_management_contracts::*;
use serde_json::Value;
const OUTPUT_LIMIT_BYTES: usize = 1024 * 1024;
pub(crate) fn decode(
    event: &str,
    raw: HookRawOutput,
    command: bool,
) -> Result<HookResult, HookError> {
    let exited_successfully = raw.exit_code == 0;
    let mut result = decode_inner(event, raw, command)?;
    result.succeeded = exited_successfully && result.decision != Some(HookDecision::Deny);
    if matches!(
        result.decision,
        Some(HookDecision::Deny | HookDecision::Defer)
    ) {
        result.updated_input = None;
        result.worktree_path = None;
    }
    if event == "PreCompact" {
        result.stop_loop = false;
        result.wake_session = false;
        result.system_message = None;
        result.additional_context = None;
        result.context_artifact = None;
    }
    if event == "Notification" {
        result.decision = None;
        result.stop_loop = false;
        result.reason = None;
        result.system_message = None;
    }
    if event == "PostCompact" {
        result.decision = None;
        result.reason = None;
        result.stop_loop = false;
        result.system_message = None;
        result.additional_context = None;
        result.context_artifact = None;
    }
    if matches!(event, "CwdChanged" | "FileChanged") {
        result.stop_loop = false;
    }
    if event == "MessageDisplay" {
        result.decision = None;
        result.reason = None;
        result.stop_loop = false;
        result.system_message = None;
        result.additional_context = None;
        result.context_artifact = None;
    }
    if event == "WorktreeCreate"
        && result.decision != Some(HookDecision::Deny)
        && result.worktree_path.is_none()
    {
        return Err(HookError::Execution("missing worktree path".into()));
    }
    if event == "Setup" {
        // Claude: Setup cannot veto execution and JSON decision/context outputs are
        // discarded. Environment carriage is the only supported Setup side effect.
        result.decision = None;
        result.reason = None;
        result.stop_loop = false;
        result.stop_reason = None;
        result.additional_context = None;
        result.context_artifact = None;
        result.system_message = None;
    }
    if event == "InstructionsLoaded" {
        // Claude: this event is observability-only; JSON decision/context outputs
        // are discarded. It must not become an implicit context injection path.
        result.decision = None;
        result.reason = None;
        result.stop_loop = false;
        result.stop_reason = None;
        result.additional_context = None;
        result.context_artifact = None;
        result.system_message = None;
    }
    Ok(result)
}
fn decode_inner(event: &str, raw: HookRawOutput, command: bool) -> Result<HookResult, HookError> {
    // Audit trail: raw exit code, when the handler produced one, travels with the result.
    let mut result = HookResult {
        exit_code: Some(raw.exit_code),
        ..Default::default()
    };
    if raw.stdout.len() > OUTPUT_LIMIT_BYTES || raw.stderr.len() > OUTPUT_LIMIT_BYTES {
        return Err(HookError::Execution("output limit exceeded".into()));
    }
    result.environment_script = raw.environment_script;
    if event == "SessionEnd" {
        return if raw.exit_code == 0 {
            Ok(result)
        } else if raw.exit_code == 2 && command {
            result.reason = Some(if raw.stderr.is_empty() {
                raw.stdout
            } else {
                raw.stderr
            });
            Ok(result)
        } else {
            Err(HookError::Execution(format!("exit {}", raw.exit_code)))
        };
    }
    if event == "WorktreeCreate"
        && command
        && raw.exit_code == 0
        && !raw.stdout.trim_start().starts_with('{')
    {
        let path_output = strip_ansi(&raw.stdout);
        result.worktree_path = path_output
            .lines()
            .rev()
            .find(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_owned());
        if result.worktree_path.is_none() {
            return Err(HookError::Execution("missing worktree path".into()));
        }
        return Ok(result);
    }
    if raw.exit_code == 2 && command {
        if exit_two_blocks(event) {
            result.decision = Some(HookDecision::Deny);
            result.wake_session = true;
            result.reason = Some(if raw.stderr.is_empty() {
                raw.stdout
            } else {
                raw.stderr
            });
            return Ok(result);
        }
        if exit_two_is_ignored(event) {
            return Ok(result);
        }
        if !exit_two_shows_stderr(event) {
            return Err(HookError::Execution("exit 2".into()));
        }
        result.reason = Some(if raw.stderr.is_empty() {
            raw.stdout
        } else {
            raw.stderr
        });
        return Ok(result);
    }
    if raw.exit_code != 0 {
        return Err(HookError::Execution(format!(
            "exit {}: {}",
            raw.exit_code,
            safe_stderr(&raw.stderr)
        )));
    }
    if event == "PreCompact" && command && !raw.stdout.trim_start().starts_with('{') {
        let instructions = strip_ansi(&raw.stdout).trim().to_owned();
        if !instructions.is_empty() {
            result.custom_instructions = Some(instructions);
        }
        return Ok(result);
    }
    let text = raw
        .stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    let value: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => {
            if command && text.is_empty() {
                return Ok(result);
            }
            return Err(HookError::Execution("hook.output_parse_failed".into()));
        }
    };
    if !value.is_object() {
        return Err(HookError::Execution("output must be an object".into()));
    }
    result.stop_loop = value.get("continue") == Some(&Value::Bool(false));
    result.stop_reason = value
        .get("stopReason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    result.system_message = value
        .get("systemMessage")
        .and_then(Value::as_str)
        .map(str::to_owned);
    result.reason = value
        .get("reason")
        .or_else(|| value.get("stopReason"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if event == "StopFailure" {
        result = HookResult::default();
        result.effects.terminal_sequence = value
            .get("terminalSequence")
            .and_then(Value::as_str)
            .map(str::to_owned);
        return Ok(result);
    }
    if value.get("decision").and_then(Value::as_str) == Some("block") {
        result.decision = Some(HookDecision::Deny);
    }
    if event == "PreToolUse" && value.get("decision").and_then(Value::as_str) == Some("approve") {
        result.decision = Some(HookDecision::Allow);
    }
    if let Some(output) = value.get("hookSpecificOutput") {
        if !output.is_object() {
            return Err(HookError::Execution(
                "hookSpecificOutput must be an object".into(),
            ));
        }
        let event_name_matches = output
            .get("hookEventName")
            .is_none_or(|name| name.as_str() == Some(event));
        if event_name_matches {
            decode_event_effects(event, output, &mut result)?;
            if output.get("classifierContext").is_some() {
                result
                    .diagnostics
                    .push("hook.classifier_context_ignored".into());
            }
            if matches!(event, "PostToolUse" | "SessionStart" | "UserPromptSubmit") {
                result.system_message =
                    string_field(output, "systemMessage")?.or(result.system_message);
            }
            result.additional_context = output
                .get("additionalContext")
                .and_then(Value::as_str)
                .map(str::to_owned);
            decode_permissions(event, output, &mut result)?;
            result.permission_updates = output.get("updatedPermissions").cloned();
        }
    }
    if matches!(event, "Stop" | "SubagentStop") {
        if result
            .additional_context
            .as_ref()
            .is_some_and(|text| !text.is_empty())
        {
            result.decision = Some(HookDecision::Deny);
        }
        if result.stop_loop {
            result.decision = None;
        }
    }
    if event == "PermissionDenied"
        && value
            .get("hookSpecificOutput")
            .and_then(|output| output.get("retry"))
            .and_then(Value::as_bool)
            == Some(true)
    {
        // Hook-management has no dedicated retry channel yet. Convert the retry
        // marker into the existing model-facing reminder so old scripts still
        // influence the next model turn.
        let retry_message = "The PermissionDenied hook indicated this command is now approved. You may retry it if you would like.";
        result.additional_context = Some(match result.additional_context.take() {
            Some(context) => format!("{context}\n{retry_message}"),
            None => retry_message.into(),
        });
    }
    Ok(result)
}

fn decode_event_effects(
    event: &str,
    output: &Value,
    result: &mut HookResult,
) -> Result<(), HookError> {
    if event == "Stop" {
        if let Some(decision) = output.get("decision").and_then(Value::as_str) {
            result.decision = Some(match decision {
                "continue" => HookDecision::Deny,
                "block" => HookDecision::Allow,
                _ => {
                    result.diagnostics.push("hook.invalid_stop_decision".into());
                    HookDecision::Deny
                }
            });
        }
        result.reason = output
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(result.reason.take());
    }
    if event == "Elicitation"
        && let Some(response) = output.get("response")
    {
        if !response.is_object() {
            return Err(HookError::Execution(
                "elicitation response must be an object".into(),
            ));
        }
        result.effects.elicitation_response = Some(response.clone());
    }
    if event == "UserPromptSubmit" {
        result.effects.session_title = string_field(output, "sessionTitle")?;
        // 用户输入改写：hook 返回替换后的输入（`{"text": …, "parts": […]}`），
        // 也接受纯字符串作为便捷写法。改写后由输入准入链路落进会话。
        if let Some(updated) = output.get("updatedInput") {
            result.updated_input = Some(match updated {
                Value::String(text) => serde_json::json!({ "text": text }),
                Value::Object(_) => updated.clone(),
 _ => {
                    return Err(HookError::Execution(
                        "updatedInput must be an object or a string".into(),
                    ));
                }
            });
        }
    }
    if matches!(event, "SessionStart" | "CwdChanged" | "FileChanged") {
        result.effects.session_title = string_field(output, "sessionTitle")?;
        result.effects.reload_skills = output
            .get("reloadSkills")
            .map(|value| {
                value
                    .as_bool()
                    .ok_or_else(|| HookError::Execution("reloadSkills must be boolean".into()))
            })
            .transpose()?;
        result.effects.watch_paths = output
            .get("watchPaths")
            .map(|value| {
                serde_json::from_value(value.clone())
                    .map_err(|_| HookError::Execution("watchPaths must be a string array".into()))
            })
            .transpose()?;
    }
    if matches!(
        event,
        "Setup" | "SessionStart" | "CwdChanged" | "FileChanged"
    ) {
        result.env_delta = output
            .get("env_delta")
            .map(|value| {
                serde_json::from_value(value.clone()).map_err(|_| {
                    HookError::Execution("env_delta must contain string values".into())
                })
            })
            .transpose()?;
        if result.env_delta.as_ref().is_some_and(|values| {
            values.keys().any(|key| {
                key.is_empty()
                    || !key
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                    || key.as_bytes()[0].is_ascii_digit()
            })
        }) {
            return Err(HookError::Execution("invalid environment key".into()));
        }
    }
    if event == "SessionStart" {
        result.effects.initial_user_message = string_field(output, "initialUserMessage")?;
    }
    if event == "PostToolUse" {
        // Claude: 两个字段作用域不同，可以同时出现，必须分开保留。
        // `updatedToolOutput` 对所有工具生效；`updatedMCPToolOutput` 只对 MCP 工具生效。
        result.updated_tool_output = output.get("updatedToolOutput").cloned();
        result.updated_mcp_tool_output = output.get("updatedMCPToolOutput").cloned();
    }
    if event == "WorktreeCreate" {
        result.worktree_path = string_field(output, "worktreePath")?;
    }
    if event == "MessageDisplay" {
        result.effects.display_content = string_field(output, "displayContent")?;
    }
    if event == "PostCompact" {
        // 旧语义：PostCompact 出参仅用于 TUI 展示，不写转录、不影响压缩结果。
        // 展示通道待 owning 提供，先解析留存。
        result.effects.display_content = string_field(output, "userDisplayMessage")?;
    }
    if event == "Notification" {
        result.effects.terminal_sequence = string_field(output, "terminalSequence")?;
    }
    if matches!(event, "Elicitation" | "ElicitationResult") {
        result.effects.elicitation_action = string_field(output, "action")?;
        if result
            .effects
            .elicitation_action
            .as_deref()
            .is_some_and(|action| !matches!(action, "accept" | "decline" | "cancel"))
        {
            return Err(HookError::Execution("invalid elicitation action".into()));
        }
        result.effects.elicitation_content = output.get("content").cloned();
    }
    Ok(())
}

fn decode_permissions(
    event: &str,
    output: &Value,
    result: &mut HookResult,
) -> Result<(), HookError> {
    if event == "PreToolUse" {
        result.updated_input = output.get("updatedInput").cloned();
        if let Some(input) = &result.updated_input
            && !input.is_object()
        {
            return Err(HookError::Execution(
                "updatedInput must be an object".into(),
            ));
        }
    }
    if matches!(event, "PreToolUse" | "PermissionRequest") {
        if let Some(decision) = output.get("permissionDecision") {
            let parsed = match decision.as_str() {
                Some("passthrough") => None,
                Some("allow") => Some(HookDecision::Allow),
                Some("deny") => Some(HookDecision::Deny),
                Some("ask") => Some(HookDecision::Ask),
                Some("defer") => Some(HookDecision::Defer),
                _ => {
                    result
                        .diagnostics
                        .push("hook.invalid_permission_decision".into());
                    Some(HookDecision::Deny)
                }
            };
            result.decision = result.decision.max(parsed);
        }
        result.reason = output
            .get("permissionDecisionReason")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(result.reason.take());
    }
    if event == "PermissionRequest"
        && let Some(decision) = output.get("decision")
    {
        let parsed = Some(match decision.get("behavior").and_then(Value::as_str) {
            Some("allow") => HookDecision::Allow,
            Some("deny") => HookDecision::Deny,
            _ => return Err(HookError::Execution("invalid approval decision".into())),
        });
        result.decision = result.decision.max(parsed);
        result.reason = decision
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if decision.get("interrupt").and_then(Value::as_bool) == Some(true)
            && result.decision == Some(HookDecision::Deny)
        {
            result.stop_loop = true;
        }
        if decision.get("updatedInput").is_some() {
            result
                .diagnostics
                .push("hook.permission_input_ignored".into());
        }
        result.permission_updates = decision.get("updatedPermissions").cloned();
    }
    Ok(())
}

fn string_field(value: &Value, key: &str) -> Result<Option<String>, HookError> {
    value
        .get(key)
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| HookError::Execution(format!("{key} must be a string")))
        })
        .transpose()
}

fn strip_ansi(text: &str) -> String {
    let mut output = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            output.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for code in chars.by_ref() {
                    if ('@'..='~').contains(&code) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(code) = chars.next() {
                    if code == '\u{7}' {
                        break;
                    }
                    if code == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    output
}

fn safe_stderr(text: &str) -> String {
    strip_ansi(text)
        .lines()
        .take(8)
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if [
                "token=",
                "token:",
                "secret",
                "password",
                "api_key",
                "api-key",
                "authorization:",
                "bearer ",
            ]
            .iter()
            .any(|marker| lower.contains(marker))
            {
                "[redacted sensitive stderr]".into()
            } else {
                line.chars()
                    .filter(|ch| !ch.is_control() || *ch == '\t')
                    .take(512)
                    .collect::<String>()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Claude defines exit code 2 per event. A shared "exit 2 means deny" rule would
/// turn post-action diagnostics into false vetoes and would let PermissionRequest
/// scripts accidentally reject an approval boundary.
fn exit_two_blocks(event: &str) -> bool {
    matches!(
        event,
        "PreToolUse"
            | "UserPromptSubmit"
            | "Stop"
            | "SubagentStop"
            | "TeammateIdle"
            | "TaskCreated"
            | "TaskCompleted"
            | "ConfigChange"
            | "PreCompact"
            | "Elicitation"
            | "ElicitationResult"
    )
}

fn exit_two_is_ignored(event: &str) -> bool {
    matches!(
        event,
        "PermissionRequest"
            | "Setup"
            | "PermissionDenied"
            | "Notification"
            | "StopFailure"
            | "InstructionsLoaded"
            | "MessageDisplay"
    )
}

fn exit_two_shows_stderr(event: &str) -> bool {
    matches!(
        event,
        "PostToolUse"
            | "PostToolUseFailure"
            | "SubagentStart"
            | "SessionStart"
            | "SessionEnd"
            | "CwdChanged"
            | "FileChanged"
            | "DirectoryAdded"
            | "PostCompact"
    )
}
