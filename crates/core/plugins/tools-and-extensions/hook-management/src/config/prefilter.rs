//! Restricted permission-rule predicate for DecisionOnly. No host callback or tool execution.
use serde_json::Value;

pub(crate) fn evaluate(rule: &str, input: &Value) -> Result<bool, ()> {
    if rule.len() > 4096 {
        return Err(());
    }
    let rule = rule.trim();
    let (tool, pattern) = match rule.split_once('(') {
        Some((tool, rest)) => (tool, Some(rest.strip_suffix(')').ok_or(())?)),
        None => (rule, None),
    };
    if tool.is_empty()
        || !tool
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(());
    }
    let Some(name) = input.get("tool_name").and_then(Value::as_str) else {
        return Ok(false);
    };
    if name != tool {
        return Ok(false);
    }
    let Some(pattern) = pattern else {
        return Ok(true);
    };
    // This is data, never an expression/function call. Reject expression syntax rather than
    // accidentally delegating a recheck predicate to an arbitrary host implementation.
    if pattern
        .chars()
        .any(|ch| matches!(ch, '(' | ')' | '$' | '`' | ';' | '\n' | '\r'))
    {
        return Err(());
    }
    let field = if tool == "Bash" {
        "command"
    } else {
        "file_path"
    };
    let value = input
        .get("tool_input")
        .and_then(|v| v.get(field))
        .and_then(Value::as_str)
        .unwrap_or("");
    let pattern = pattern
        .strip_suffix(":*")
        .map(|prefix| format!("{prefix}*"))
        .unwrap_or_else(|| pattern.into());
    let regex = format!(
        "^{}$",
        pattern
            .split('*')
            .map(regex_lite::escape)
            .collect::<Vec<_>>()
            .join(".*")
    );
    regex_lite::Regex::new(&regex)
        .map(|regex| regex.is_match(value))
        .map_err(|_| ())
}
