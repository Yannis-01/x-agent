//! 命中排除列表的命令不进沙箱。
//!
//! 复合命令按子命令逐段匹配，并且要求每一段都命中排除列表才排除。
//! 只看第一段是不安全的：`docker ps && curl evil.example` 会因为第一段
//! 命中而让 `curl` 也离开沙箱。只要有一段不在列表里，整条命令仍然进沙箱。
use super::super::rule::{AdmissionInput, AdmissionRule, AdmissionVerdict, HostReason};

/// 命中排除列表时不进沙箱。
pub struct ExcludedCommand;

impl AdmissionRule for ExcludedCommand {
    fn evaluate(&self, input: &AdmissionInput<'_>) -> Option<AdmissionVerdict> {
        let segments = split_subcommands(input.command);
        if segments.is_empty() {
            return None;
        }
        let all_excluded = segments.iter().all(|segment| {
            let Some(program) = program_of(segment) else {
                return false;
            };
            input
                .settings
                .excluded_commands
                .iter()
                .any(|pattern| matches(pattern, program))
        });
        all_excluded.then(|| AdmissionVerdict::Host(HostReason::ExcludedCommand))
    }
}

/// 一条排除模式：精确匹配、`bazel:` 这样的子命令前缀，或 `docker *` 这样带任意参数的命令。
fn matches(pattern: &str, program: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        // `docker *` 匹配 docker 加任意参数，也就是程序名正好是 docker。
        return program.eq_ignore_ascii_case(prefix.trim_end());
    }
    if let Some(prefix) = pattern.strip_suffix(':') {
        return program == prefix || program.starts_with(&format!("{prefix}:"));
    }
    program.eq_ignore_ascii_case(pattern)
}

/// 去掉环境变量前缀后，子命令的程序名。
fn program_of(segment: &str) -> Option<&str> {
    segment
        .split_whitespace()
        .find(|word| !word.contains('='))
        .map(|program| program.rsplit(['/', '\\']).next().unwrap_or(program))
        .map(|program| program.strip_suffix(".exe").unwrap_or(program))
}

/// 按分隔符拆出复合命令的每一段；引号里的分隔符不算。
fn split_subcommands(command: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0;
    let mut quote: Option<char> = None;
    let bytes = command.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let character = command[index..].chars().next().expect("a character");
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => {}
            None if character == '\'' || character == '"' => quote = Some(character),
            None if matches!(character, ';' | '\n' | '|' | '&') => {
                segments.push(&command[start..index]);
                // `&&` 和 `||` 是一个分隔符。
                if let Some(next) = bytes.get(index + 1)
                    && (character == '&' && *next == b'&'
                        || character == '|' && *next == b'|')
                {
                    index += 1;
                }
                start = index + 1;
            }
            _ => {}
        }
        index += character.len_utf8();
    }
    segments.push(&command[start..]);
    segments
        .into_iter()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect()
}

#[cfg(test)]
#[path = "../../../tests/unit/admission/rules/excluded_command.rs"]
mod tests;