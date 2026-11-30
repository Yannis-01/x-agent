//! Workspace environment and public per-project preferences owned by session management.
use core_contracts::settings::*;
use serde_json::Value;

fn fields() -> &'static [FieldSpec] {
    static FIELDS: std::sync::LazyLock<Vec<FieldSpec>> = std::sync::LazyLock::new(|| {
        let mut fields = declared_fields(include_str!("settings_fields.json"));
        fields.extend([
            FieldSpec::object("env").open(),
            FieldSpec::object("projects").open(),
        ]);
        fields
    });
    &FIELDS
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields().iter().cloned())
        .with_validator("session/1", validate)
        .with_public_projection("session/public/1", project_public)
}

fn validate(source: Option<ConfigSource>, values: &Document) -> Vec<FieldDiagnostic> {
    let mut errors = validate_registered_fields(fields(), source, values);
    if values
        .get("env")
        .and_then(Value::as_object)
        .is_some_and(|env| env.values().any(|v| !v.is_null() && !v.is_string()))
    {
        errors.push(FieldDiagnostic {
            source,
            path: "env".into(),
            message: "Environment values must be strings".into(),
        });
    }
    if values
        .get("projects")
        .and_then(Value::as_object)
        .is_some_and(|projects| {
            projects.values().any(|v| {
                !v.is_null()
                    && v.as_object()
                        .is_none_or(|record| !record.iter().all(|(k, v)| valid_project_value(k, v)))
            })
        })
    {
        errors.push(FieldDiagnostic {
            source,
            path: "projects".into(),
            message: "Invalid public project settings".into(),
        });
    }
    errors
}

fn project_field(key: &str) -> Option<FieldType> {
    match key {
        "activeWorktreeSession" => Some(FieldType::Object),
        "hasTrustDialogAccepted" | "enableAllProjectMcpServers" => Some(FieldType::Boolean),
        "allowedTools"
        | "enabledMcpjsonServers"
        | "disabledMcpjsonServers"
        | "disabledMcpServers"
        | "enabledMcpServers" => Some(FieldType::Array),
        _ => None,
    }
}

fn worktree_field(key: &str) -> Option<FieldType> {
    match key {
        "originalCwd" | "worktreePath" | "worktreeName" | "originalBranch" | "sessionId" => {
            Some(FieldType::String)
        }
        "hookBased" => Some(FieldType::Boolean),
        _ => None,
    }
}

fn matches_kind(value: &Value, kind: Option<FieldType>) -> bool {
    if value.is_null() {
        return true;
    }
    match kind {
        Some(FieldType::Array) => value
            .as_array()
            .is_some_and(|a| a.iter().all(Value::is_string)),
        Some(FieldType::Object) => value.is_object(),
        Some(FieldType::Boolean) => value.is_boolean(),
        Some(FieldType::String) => value.is_string(),
        // Preserve unrecognized private siblings while validating a legacy on-disk record.
        None => true,
        _ => false,
    }
}

fn valid_project_value(key: &str, value: &Value) -> bool {
    if key == "activeWorktreeSession"
        && let Some(record) = value.as_object()
    {
        return record
            .iter()
            .all(|(k, v)| matches_kind(v, worktree_field(k)));
    }
    matches_kind(value, project_field(key))
}

fn project_public(document: &mut Document) {
    if let Some(env) = document.get_mut("env").and_then(Value::as_object_mut) {
        env.retain(|name, value| public_env_key(name) && (value.is_string() || value.is_null()));
    }
    if let Some(projects) = document.get_mut("projects").and_then(Value::as_object_mut) {
        projects.retain(|_, entry| {
            let Some(fields) = entry.as_object_mut() else {
                return entry.is_null();
            };
            fields.retain(|key, value| {
                if key == "activeWorktreeSession"
                    && let Some(record) = value.as_object_mut()
                {
                    record.retain(|k, v| {
                        worktree_field(k).is_some_and(|kind| matches_kind(v, Some(kind)))
                    });
                    return !record.is_empty();
                }
                project_field(key).is_some_and(|kind| matches_kind(value, Some(kind)))
            });
            !fields.is_empty()
        });
    }
}

fn public_env_key(key: &str) -> bool {
    matches!(
        key,
        "LANG" | "LANGUAGE" | "TZ" | "TERM" | "NO_COLOR" | "COLORTERM"
    ) || key.strip_prefix("LC_").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_uppercase() || c == b'_')
    })
}
