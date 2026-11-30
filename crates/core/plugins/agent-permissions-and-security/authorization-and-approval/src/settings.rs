//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> &'static [FieldSpec] {
    static FIELDS: std::sync::LazyLock<Vec<FieldSpec>> = std::sync::LazyLock::new(|| {
        let mut fields = declared_fields(include_str!("settings_fields.json"));
        for field in fields
            .iter_mut()
            .filter(|f| matches!(f.path.as_str(), "permission" | "permissions"))
        {
            field.writable = Some(vec![
                WritableSource::User,
                WritableSource::Project,
                WritableSource::Local,
            ]);
        }
        fields
    });
    &FIELDS
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields().iter().cloned()).with_validator(
        "permission/1",
        |source, values| {
            let mut errors = validate_registered_fields(fields(), source, values);
            if let Some(rules) = values.get("permissions").and_then(|p| p.as_object()) {
                for name in ["allow", "deny", "ask", "additionalDirectories"] {
                    if rules
                        .get(name)
                        .and_then(|r| r.as_array())
                        .is_some_and(|items| {
                            items.iter().any(|v| {
                                v.as_str().is_none_or(|s| {
                                    if name == "additionalDirectories" {
                                        s.trim().is_empty()
                                    } else {
                                        !valid_rule(s)
                                    }
                                })
                            })
                        })
                    {
                        errors.push(FieldDiagnostic {
                            source,
                            path: format!("permissions.{name}"),
                            message: if name == "additionalDirectories" {
                                "Expected non-empty directory names"
                            } else {
                                "Invalid permission rule syntax"
                            }
                            .into(),
                        });
                    }
                }
            }
            errors
        },
    )
}

fn valid_rule(rule: &str) -> bool {
    let rule = rule.trim();
    let (tool, pattern) = match rule.split_once('(') {
        None => (rule, None),
        Some((tool, rest)) => {
            let Some(pattern) = rest.strip_suffix(')') else {
                return false;
            };
            if pattern.trim().is_empty() {
                return false;
            }
            (tool, Some(pattern))
        }
    };
    if tool.starts_with("mcp__") {
        return pattern.is_none()
            && tool.split("__").all(|part| !part.is_empty())
            && !tool.contains([')', ' ']);
    }
    if tool.is_empty()
        || tool.contains(')')
        || tool.chars().any(char::is_whitespace)
        || tool.starts_with(char::is_lowercase)
    {
        return false;
    }
    if let Some(pattern) = pattern {
        let mut depth = 0usize;
        let mut escaped = false;
        for c in pattern.chars() {
            if escaped {
                escaped = false;
                continue;
            }
            match c {
                '\\' => escaped = true,
                '(' => depth += 1,
                ')' if depth == 0 => return false,
                ')' => depth -= 1,
                _ => (),
            }
        }
        if depth != 0 || escaped {
            return false;
        }
        if pattern.contains(":*") {
            if matches!(tool, "Read" | "Edit" | "Write" | "Glob" | "Grep") {
                return false;
            }
            if matches!(tool, "Bash" | "PowerShell")
                && (!pattern.ends_with(":*") || pattern == ":*")
            {
                return false;
            }
        }
    }
    true
}
