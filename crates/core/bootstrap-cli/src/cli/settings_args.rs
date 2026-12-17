//! Extract per-invocation settings before dispatching the local TUI or headless command.

use configuration_and_feature_flags_contracts::settings::ConfigSource;
use std::ffi::{OsStr, OsString};

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/settings_args.rs"]
mod tests;

#[derive(Default)]
pub(super) struct SettingsArgs {
    pub(super) settings: Option<OsString>,
    pub(super) sources: Option<Vec<ConfigSource>>,
    pub(super) accept_inherited: bool,
}

fn parse_sources(value: &OsStr) -> Result<Vec<ConfigSource>, String> {
    use ConfigSource::{Additional, Local, Project, User, UserLocal};

    const INVALID: &str =
        "invalid --setting-sources: expected a comma-separated list of file sources";
    let csv = value.to_str().ok_or(INVALID)?.trim();
    if csv.is_empty() {
        return Ok(Vec::new());
    }
    let mut selected = Vec::new();
    for name in csv.split(',').map(str::trim) {
        let source = match name {
            "user" | "userSettings" => User,
            "userLocalSettings" => UserLocal,
            "additionalSettings" => Additional,
            "project" | "projectSettings" => Project,
            "local" | "localSettings" => Local,
            _ => return Err(INVALID.into()),
        };
        if !selected.contains(&source) {
            selected.push(source);
        }
    }
    // The workspace resolver supplies Plugin and Flag independently of this file filter.
    Ok(ConfigSource::ALL
        .into_iter()
        .filter(|s| selected.contains(s))
        .collect())
}

// Match the command framework's leading output-format option. In particular, serve
// owns its existing --settings <profile.yaml> and must see its original arguments.
fn management_command(mut args: &[OsString]) -> bool {
    while let Some((first, rest)) = args.split_first() {
        if first == "--output-format" {
            let Some((value, tail)) = rest.split_first() else {
                break;
            };
            if value.as_encoded_bytes().starts_with(b"-") {
                break;
            }
            args = tail;
        } else if first.as_encoded_bytes().starts_with(b"--output-format=") {
            args = rest;
        } else {
            return super::is_service_startup(first, true)
                || matches!(
                    first.to_str(),
                    Some(
                        "serve"
                            | "generate"
                            | "plugin"
                            | "plugins"
                            | "auth"
                            | "platform-login"
                            | "--prepare-update-task"
                    )
                );
        }
    }
    false
}

// Protect the next token of valued options, including a token that looks like a
// settings switch. -p/--print and --resume can precede the extracted switches.
fn takes_value(name: &str) -> bool {
    matches!(
        name,
        "--model"
            | "--agent"
            | "--permission-mode"
            | "--system-prompt"
            | "--system-prompt-file"
            | "--append-system-prompt"
            | "--allowed-tools"
            | "--tools"
            | "--disallowed-tools"
            | "--add-dir"
            | "--output-format"
            | "--server-url"
            | "--server-token"
            | "--auth-token"
            | "--binary"
            | "--server-dir"
            | "--server-workspace"
            | "--directory"
            | "-C"
            | "--resume-session-id"
            | "--session-id"
            | "--sessions"
            | "--name"
            | "--session-title"
            | "--app-id"
            | "--api-key"
            | "--provider-id"
            | "--model-id"
            | "--set-x-auth-token"
            | "--inspector"
    )
}

fn option(arg: &OsStr) -> (&str, Option<&OsStr>) {
    let bytes = arg.as_encoded_bytes();
    let Some(index) = bytes.iter().position(|&byte| byte == b'=') else {
        return (arg.to_str().unwrap_or_default(), None);
    };
    let name = std::str::from_utf8(&bytes[..index]).unwrap_or_default();
    // SAFETY: this suffix of the original OsStr starts immediately after ASCII '='.
    let value = unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[index + 1..]) };
    (name, Some(value))
}

pub(super) fn extract(args: &mut Vec<OsString>) -> Result<SettingsArgs, String> {
    let mut result = SettingsArgs::default();
    if management_command(args) {
        return Ok(result);
    }

    let mut remaining = Vec::with_capacity(args.len());
    let mut tokens = args.iter().peekable();
    let mut unsupported = false;
    let mut help = false;
    while let Some(arg) = tokens.next() {
        if arg == "--" {
            remaining.push(arg.clone());
            remaining.extend(tokens.cloned());
            break;
        }
        let (name, inline) = option(arg);
        if matches!(name, "--settings" | "--setting-sources") {
            let value = inline
                .or_else(|| {
                    tokens
                        .next_if(|next| !next.as_encoded_bytes().starts_with(b"-"))
                        .map(OsString::as_os_str)
                })
                .ok_or_else(|| format!("{name} requires a value"))?;
            if name == "--settings" {
                if value.is_empty() {
                    return Err("--settings requires a file path or JSON object".into());
                }
                if result.settings.is_some() {
                    return Err("--settings may be specified only once".into());
                }
                result.settings = Some(value.to_owned());
            } else {
                if result.sources.is_some() {
                    return Err("--setting-sources may be specified only once".into());
                }
                result.sources = Some(parse_sources(value)?);
            }
            continue;
        }
        unsupported |= matches!(
            name,
            "--server-url"
                | "--server-token"
                | "--auth-token"
                | "--binary"
                | "--replay"
                | "--terminal-check"
                | "--version"
                | "-V"
                | "-v"
        );
        help |= matches!(name, "--help" | "-h");
        remaining.push(arg.clone());
        if inline.is_none()
            && takes_value(name)
            && let Some(value) = tokens.next_if(|next| *next != "--")
        {
            remaining.push(value.clone());
        }
    }
    result.accept_inherited = !unsupported && !help;
    if result.settings.is_none() && result.sources.is_none() {
        return Ok(result);
    }
    if unsupported || management_command(&remaining) {
        return Err(
            "--settings and --setting-sources require a local interactive or print command".into(),
        );
    }
    *args = remaining;
    Ok(if help {
        SettingsArgs::default()
    } else {
        result
    })
}
