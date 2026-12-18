use super::Entry;
use futures_util::FutureExt;
use hook_management_contracts::*;

/// A literal or compiled matcher is pure. Conditions, selected handlers and
/// host-provided matchers may run commands, even when they eventually decline.
pub(crate) fn guard_external_effects(event: &str) -> Result<(), HookError> {
    if matches!(event, "PreToolUse" | "PermissionRequest")
        && let Some(bridge) = core_runtime_services::recovery::approval_bridge()
        && !bridge.external_hook()
    {
        return Err(HookError::Retired);
    }
    Ok(())
}

pub(crate) async fn matches(
    entry: &Entry,
    req: &ExecuteCodeAgentHookRequest,
    host: &dyn HookHost,
    diagnostics: &mut Vec<String>,
) -> Result<bool, HookError> {
    let Some(pattern) = &entry.matcher else {
        return Ok(true);
    };
    let Some(field) = super::snapshot::match_field(&entry.event) else {
        return Ok(true);
    };
    let value = req
        .input
        .get(field)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if pattern.is_empty() || pattern == "*" {
        return Ok(true);
    }
    let literal = pattern.chars().all(|ch| {
        ch.is_ascii_alphanumeric()
            || ch == '_'
            || ch == '|'
            || (entry.origin.dialect == HookDialect::Claude && matches!(ch, '-' | ' ' | ','))
    });
    if literal {
        return Ok(literal_match(pattern, value, entry.origin.dialect));
    }
    if entry.origin.dialect == HookDialect::Claude {
        guard_external_effects(&entry.event)?;
        let result = std::panic::AssertUnwindSafe(async { host.matches(pattern, value).await })
            .catch_unwind()
            .await;
        let (matched, available) = match result {
            Ok(Ok(matched)) => (matched, true),
            Ok(Err(HookError::Unavailable(_))) => {
                diagnostics.push("hook.matcher.js_regex_runtime_missing".into());
                (false, false)
            }
            _ => {
                diagnostics.push("hook.matcher.execution_failed".into());
                (false, true)
            }
        };
        assert!(
            entry.origin.dialect != HookDialect::Claude || available || !matched,
            "Claude matcher must not fallback to regex-lite"
        );
        // No regex-lite fallback is present on this branch.
        return Ok(matched);
    }
    Ok(entry
        .compiled_matcher
        .as_ref()
        .is_some_and(|regex| regex.is_match(value)))
}

/// Literal matcher semantics shared across dialects. `Write|Edit` splits on
/// `|`/`,`; Codex maps patch/agent aliases; CodeAgent and Claude accept the
/// legacy `Task` name for the `Agent` dispatch tool; a server-level
/// `mcp__server` pattern matches every `mcp__server__tool` (old CodeAgent and
/// Claude treat matchers as unanchored regexes, so a server prefix matched).
fn literal_match(pattern: &str, value: &str, dialect: HookDialect) -> bool {
    let names: Vec<&str> = if dialect == HookDialect::Codex {
        match value {
            "Write" | "Edit" => vec![value, "apply_patch"],
            "Agent" => vec![value, "spawn_agent"],
            "apply_patch" => vec![value, "Write", "Edit"],
            "spawn_agent" => vec![value, "Agent"],
            _ => vec![value],
        }
    } else if dialect == HookDialect::CodeAgent {
        match value {
            "PowerShell" | "powershell" => vec![value, "Bash", "bash"],
            "Bash" | "bash" => vec![value, "PowerShell", "powershell"],
            "Agent" => vec![value, "Task"],
            "Task" => vec![value, "Agent"],
            _ => vec![value],
        }
    } else {
        match value {
            "Agent" => vec![value, "Task"],
            "Task" => vec![value, "Agent"],
            _ => vec![value],
        }
    };
    pattern.split(['|', ',']).any(|candidate| {
        if names.contains(&candidate) {
            return true;
        }
        candidate.starts_with("mcp__")
            && !candidate["mcp__".len()..].contains("__")
            && (value == candidate || value.starts_with(&format!("{candidate}__")))
    })
}

#[cfg(test)]
#[path = "../../tests/unit/config/matcher.rs"]
mod tests;
