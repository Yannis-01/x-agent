use hook_management_contracts::*;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
#[derive(Clone)]
pub(crate) struct Entry {
    pub matcher_block: usize,
    pub event: String,
    pub matcher: Option<String>,
    pub compiled_matcher: Option<std::sync::Arc<regex_lite::Regex>>,
    pub definition: HookDefinition,
    pub origin: HookOrigin,
    pub id: String,
}
#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    pub settings_disabled: bool,
    pub generation: u64,
    pub entries: Vec<Entry>,
    pub diagnostics: Vec<String>,
}
// The event table is shared with callers through hook-management-contracts.
pub use hook_management_contracts::canonical_event;
pub use hook_management_contracts::{ALIASES, EVENTS};
/// Events with a real producer in this process. `InstructionsLoaded` is in the
/// settings catalog for compatibility but nothing dispatches it yet.
pub(crate) fn trigger_available(event: &str) -> bool {
    (EVENTS[..28].contains(&event) && event != "InstructionsLoaded")
        || matches!(
            event,
            "UserPromptExpansion" | "PreModelRequest" | "PostModelRequest"
        )
}
pub(crate) fn build(registrations: Vec<HookRegistration>) -> Result<Snapshot, HookError> {
    let mut snapshot = Snapshot::default();
    let disabled = registrations
        .iter()
        .rev()
        .find_map(|r| r.settings.get("disableAllHooks").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    snapshot.settings_disabled = disabled;
    for registration in registrations {
        let origin = registration.origin;
        if origin.level == HookLevel::Managed {
            snapshot
                .diagnostics
                .push("hook.managed_source_unsupported".into());
            continue;
        }
        if origin.id.is_empty() || origin.content_hash.is_empty() || !origin.cwd.is_absolute() {
            return Err(HookError::Invalid(
                "origin requires id, content hash and absolute canonical cwd".into(),
            ));
        }
        let settings = &registration.settings;
        let Some(hooks) = settings.get("hooks") else {
            continue;
        };
        let hooks = hooks
            .as_object()
            .ok_or_else(|| HookError::Invalid("hooks must be an object".into()))?;
        let unknown = hooks
            .keys()
            .filter(|key| !crate::codec::accepts(origin.dialect, key))
            .collect::<Vec<_>>();
        if !unknown.is_empty() && origin.kind != HookSourceKind::Frontmatter {
            return Err(HookError::Invalid(format!(
                "unrecognized hook events: {unknown:?}"
            )));
        }
        let mut seen = HashSet::new();
        let names: Vec<(&str, &str)> = match origin.dialect {
            HookDialect::CodeAgent => EVENTS
                .iter()
                .map(|event| (*event, *event))
                .chain(ALIASES.iter().copied())
                .collect(),
            HookDialect::Claude => crate::codec::CLAUDE_EVENTS
                .iter()
                .map(|event| (*event, *event))
                .collect(),
            HookDialect::Codex => crate::codec::CODEX_EVENTS
                .iter()
                .map(|event| (*event, *event))
                .collect(),
        };
        for (key, event) in names {
            let Some(value) = hooks.get(key) else {
                continue;
            };
            if !trigger_available(event) {
                // Design 3.1.6.5.3: the 11 Extension events and 2 declared-only events
                // report `hook.event_not_triggered` when configured; `hook.trigger_unavailable`
                // is reserved for 28-list events whose EL-K03 dispatch point is missing.
                snapshot.diagnostics.push(format!(
                    "{}:{key}",
                    if matches!(event, "PostRewind" | "PostShellExecute")
                        || origin.dialect != HookDialect::CodeAgent
                    {
                        "hook.trigger_unavailable"
                    } else {
                        "hook.event_not_triggered"
                    }
                ));
            }
            let blocks = parse_matcher_blocks(value, origin.dialect, &mut snapshot.diagnostics)?;
            for (matcher_block, block) in blocks.into_iter().enumerate() {
                if block
                    .matcher
                    .as_ref()
                    .is_some_and(|pattern| pattern.len() > 4096)
                {
                    snapshot
                        .diagnostics
                        .push("hook.matcher_semantic_difference".into());
                    continue;
                }

                if let Some(pattern) = &block.matcher
                    && origin.dialect != HookDialect::Claude
                    && pattern != "*"
                    && !pattern
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '|')
                    && (pattern.len() > 4096 || regex_lite::Regex::new(pattern).is_err())
                {
                    snapshot
                        .diagnostics
                        .push("hook.matcher_semantic_difference".into());
                    continue;
                }
                for mut definition in block.hooks {
                    if !normalize_definition(
                        &mut definition,
                        origin.dialect,
                        event,
                        &mut snapshot.diagnostics,
                    )? {
                        continue;
                    }
                    let fingerprint =
                        serde_json::to_string(&(event, matcher_block, &block.matcher, &definition))
                            .map_err(|e| HookError::Invalid(e.to_string()))?;
                    let identity = definition.id.clone().unwrap_or_else(|| {
                        hex::encode(Sha256::digest(
                            format!("{}:{fingerprint}", origin.id).as_bytes(),
                        ))
                    });
                    if !seen.insert((
                        event.to_string(),
                        matcher_block,
                        block.matcher.clone(),
                        identity.clone(),
                    )) {
                        continue;
                    }
                    snapshot.entries.push(Entry {
                        matcher_block,
                        compiled_matcher: block
                            .matcher
                            .as_ref()
                            .filter(|pattern| {
                                pattern.as_str() != "*"
                                    && !pattern
                                        .chars()
                                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '|')
                            })
                            .and_then(|pattern| regex_lite::Regex::new(pattern).ok())
                            .map(std::sync::Arc::new),
                        event: event.into(),
                        matcher: block.matcher.clone(),
                        definition,
                        origin: origin.clone(),
                        id: identity,
                    });
                }
            }
        }
        for key in hooks.keys() {
            if !crate::codec::accepts(origin.dialect, key) {
                snapshot
                    .diagnostics
                    .push(format!("hook.unknown_event:{key}"));
            }
        }
    }
    deduplicate_sources(&mut snapshot);
    Ok(snapshot)
}
fn normalize_definition(
    definition: &mut HookDefinition,
    dialect: HookDialect,
    event: &str,
    diagnostics: &mut Vec<String>,
) -> Result<bool, HookError> {
    if dialect == HookDialect::Codex && definition.on_failure == FailurePolicy::Block {
        diagnostics.push("hook.codex.on_failure_block_unsupported".into());
        return Ok(false);
    }
    if definition.background && !matches!(definition.handler, HookHandler::Command { .. }) {
        diagnostics.push("hook.async_unsupported".into());
    }
    if definition.async_rewake && !definition.background {
        diagnostics.push("hook.async_rewake_requires_async".into());
    }
    if dialect == HookDialect::Codex
        && (!matches!(
            definition.handler,
            HookHandler::Command { .. } | HookHandler::McpTool { .. }
        ) || definition.condition.is_some()
            || definition.once
            || definition.async_rewake
            || matches!(
                &definition.handler,
                HookHandler::Command { args: Some(_), .. }
            ))
    {
        diagnostics.push("hook.codex.handler_unsupported".into());
        return Ok(false);
    }
    if dialect == HookDialect::Claude
        && event == "SessionStart"
        && !matches!(
            definition.handler,
            HookHandler::Command { .. } | HookHandler::McpTool { .. }
        )
    {
        diagnostics.push("hook.claude.handler_unsupported".into());
        return Ok(false);
    }
    if dialect == HookDialect::Codex && event == "SessionEnd" {
        definition.background = false;
    }
    if dialect == HookDialect::Claude && matches!(definition.handler, HookHandler::Callback { .. })
    {
        diagnostics.push("hook.claude.handler_unsupported".into());
        return Ok(false);
    }

    if definition
        .shell
        .as_deref()
        .is_some_and(|value| value != "powershell" && value != "bash")
    {
        diagnostics.push("hook.shell_fallback".into());
        definition.shell = None;
    }
    if !matches!(definition.handler, HookHandler::Command { .. })
        && (definition.background || definition.async_rewake)
    {
        tracing::warn!("hook.async_type_unsupported");
        diagnostics.push("hook.async_type_unsupported".into());
        return Ok(false);
    }
    if definition.async_rewake && !definition.background {
        diagnostics.push("hook.async_rewake_requires_async".into());
        definition.async_rewake = false;
    }
    #[cfg(unix)]
    if let HookHandler::Command { command, .. } = &definition.handler {
        if command.trim().is_empty() {
            return Err(HookError::Invalid("Unix hook requires command".into()));
        }
    }
    if definition
        .timeout
        .is_some_and(|value| !(1..=3600).contains(&value))
        || definition
            .timeout_ms
            .is_some_and(|value| !(1..=3600000).contains(&value))
    {
        return Err(HookError::Invalid(
            "timeout must be positive and at most one hour".into(),
        ));
    }
    Ok(true)
}

fn parse_matcher_blocks(
    value: &serde_json::Value,
    dialect: HookDialect,
    diagnostics: &mut Vec<String>,
) -> Result<Vec<HookMatcher>, HookError> {
    let mut blocks = Vec::new();
    for raw in value
        .as_array()
        .ok_or_else(|| HookError::Invalid("matcher blocks must be an array".into()))?
    {
        let matcher = raw
            .get("matcher")
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| HookError::Invalid("matcher must be a string".into()))
            })
            .transpose()?;
        let mut definitions = Vec::new();
        for raw in raw
            .get("hooks")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| HookError::Invalid("hooks must be an array".into()))?
        {
            let common = &[
                "id",
                "type",
                "timeout",
                "timeout_ms",
                "async",
                "asyncRewake",
                "once",
                "if",
                "statusMessage",
                "shell",
                "commandPowershell",
                "onFailure",
                "additionalContextLimit",
            ];
            let specific = &[
                "command",
                "args",
                "url",
                "headers",
                "allowedEnvVars",
                "server",
                "tool",
                "input",
                "prompt",
                "model",
                "callback",
                "commandWindows",
            ];
            if let Some(object) = raw.as_object() {
                for key in object.keys() {
                    if !common.contains(&key.as_str()) && !specific.contains(&key.as_str()) {
                        diagnostics.push(format!("hook.field_unsupported:{key}"));
                    }
                }
            }
            let mut normalized = raw.clone();
            if dialect == HookDialect::Codex {
                if normalized.get("type").is_none() {
                    normalized["type"] = "command".into();
                }
                #[cfg(windows)]
                if let Some(windows) = normalized.get("commandWindows").cloned() {
                    normalized["command"] = windows;
                }
            }
            match serde_json::from_value::<HookDefinition>(normalized) {
                Ok(definition) => {
                    if matches!(&definition.handler, HookHandler::McpTool {server, tool, ..} if server.is_empty() || tool.is_empty())
                    {
                        diagnostics.push("hook.mcp.invalid_config".into());
                    } else {
                        definitions.push(definition);
                    }
                }
                Err(_)
                    if raw.get("type").and_then(serde_json::Value::as_str) == Some("mcp_tool") =>
                {
                    diagnostics.push("hook.mcp.invalid_config".into())
                }
                Err(error) => return Err(HookError::Invalid(error.to_string())),
            }
        }
        blocks.push(HookMatcher {
            matcher,
            hooks: definitions,
        });
    }
    Ok(blocks)
}

fn deduplicate_sources(snapshot: &mut Snapshot) {
    let mut suppressed = std::collections::HashSet::new();
    for (index, entry) in snapshot.entries.iter().enumerate() {
        if entry.origin.dialect != HookDialect::Claude {
            continue;
        }
        if snapshot.entries.iter().any(|other| {
            other.origin.dialect == HookDialect::CodeAgent
                && other.event == entry.event
                && other.matcher == entry.matcher
                && other.matcher_block == entry.matcher_block
                && other.origin.level == entry.origin.level
                && other.origin.kind == entry.origin.kind
                && other.definition.condition == entry.definition.condition
                && serde_json::to_value(&other.definition.handler).ok()
                    == serde_json::to_value(&entry.definition.handler).ok()
        }) {
            suppressed.insert(index);
            snapshot.diagnostics.push("hook.source_deduplicated".into());
        }
    }
    let mut index = 0;
    snapshot.entries.retain(|_| {
        let retain = !suppressed.contains(&index);
        index += 1;
        retain
    });
}

pub(crate) fn match_field(event: &str) -> Option<&'static str> {
    match event {
        "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "PermissionRequest"
        | "PermissionDenied" => Some("tool_name"),
        "SessionStart" | "ConfigChange" => Some("source"),
        "PreCompact" | "PostCompact" | "Setup" => Some("trigger"),
        "SubagentStart" | "SubagentStop" => Some("agent_type"),
        "Notification" => Some("notification_type"),
        "InstructionsLoaded" => Some("load_reason"),
        "StopFailure" => Some("error"),
        "SessionEnd" => Some("reason"),
        "FileChanged" => Some("file_path"),
        _ => None,
    }
}
