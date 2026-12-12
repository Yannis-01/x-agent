//! 市场的白名单与黑名单。
//!
//! 两个列表都来自设置：`strictKnownMarketplaces` 非空时，只有与其中一项匹配的
//! 市场才能登记；`blockedMarketplaces` 中匹配的市场一律拒绝。检查发生在读取
//! 市场内容之前，被拒绝的来源不会被复制到缓存。
//!
//! 一项规则可以是一个字符串，也可以是带有 `pathPattern`（匹配路径的正则）
//! 的对象。字符串与本地的路径比较：相同，或者按 `*`、`?` 通配后相同。远程
//! 来源的规则不会匹配本地的市场，因此只列了远程来源的白名单同样会拒绝本地
//! 市场。

use plugin_management_contracts::MarketplaceSource;
use regex_lite::Regex;
use serde_json::Value;
use std::path::Path;

/// 白名单在用户级设置里的字段名。配置模块只返回登记过的字段，所以
/// [`crate::settings::SettingsAccess::register`] 也登记了它。
pub const STRICT_FIELD: &str = "strictKnownMarketplaces";

/// 黑名单在用户级设置里的字段名，同样由 [`crate::settings::SettingsAccess::register`]
/// 登记。
pub const BLOCKED_FIELD: &str = "blockedMarketplaces";

/// 白名单规则里匹配路径的正则所在的字段。
const PATH_PATTERN: &str = "pathPattern";

/// 从设置里读出的市场规则。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MarketplacePolicy {
    /// 白名单。为空时不限制。
    pub strict: Vec<Value>,
    /// 黑名单。
    pub blocked: Vec<Value>,
}

impl MarketplacePolicy {
    /// 从用户级设置的内容里读取两个列表。不是数组的字段按没有配置处理。
    pub fn from_settings(settings: &Value) -> Self {
        let list = |key: &str| {
            settings
                .get(key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        Self {
            strict: list(STRICT_FIELD),
            blocked: list(BLOCKED_FIELD),
        }
    }

    /// 一个来源能否登记为市场。不能时返回原因。
    pub fn check(&self, source: &MarketplaceSource) -> Result<(), String> {
        if let Some(rule) = self.blocked.iter().find(|rule| rule_matches(rule, source)) {
            return Err(format!(
                "the marketplace source is blocked by policy (rule {rule})"
            ));
        }
        if self.strict.is_empty() {
            return Ok(());
        }
        if self.strict.iter().any(|rule| rule_matches(rule, source)) {
            return Ok(());
        }
        Err("the marketplace source is not in the allow list".to_owned())
    }
}

/// 规则里的路径、通配模式或者正则是否能匹配一个本地的市场来源。
fn rule_matches(rule: &Value, source: &MarketplaceSource) -> bool {
    let Some(path) = source.path.as_deref().map(Path::new) else {
        return false;
    };
    let path = path.to_string_lossy().replace('\\', "/");
    let path = path.trim_end_matches('/').to_owned();
    match rule {
        Value::String(text) => wildcard_matches(text.trim(), &path),
        Value::Object(rule) => {
            if rule
                .get(PATH_PATTERN)
                .and_then(Value::as_str)
                .is_some_and(|pattern| Regex::new(pattern).is_ok_and(|regex| regex.is_match(&path)))
            {
                return true;
            }
            rule.get("path")
                .and_then(Value::as_str)
                .is_some_and(|candidate| wildcard_matches(candidate.trim(), &path))
        }
        _ => false,
    }
}

/// 比较两个路径：相同，或者在把 `*`、`?` 当作通配符之后相同。分隔符统一按
/// `/` 处理，末尾的分隔符和空的部分不影响结果；Windows 上的路径不区分大小写。
fn wildcard_matches(pattern: &str, path: &str) -> bool {
    let equal = |left: char, right: char| {
        left == right || (cfg!(windows) && left.eq_ignore_ascii_case(&right))
    };
    if !pattern.contains(['*', '?']) {
        let left = path_parts(pattern);
        let right = path_parts(path);
        return left.len() == right.len()
            && left.iter().zip(right.iter()).all(|(left, right)| {
                left.len() == right.len()
                    && left
                        .chars()
                        .zip(right.chars())
                        .all(|(left, right)| equal(left, right))
            });
    }
    let pattern: Vec<char> = pattern.replace('\\', "/").chars().collect();
    let text: Vec<char> = path.chars().collect();
    let mut next_pattern = 0_usize;
    let mut next_text = 0_usize;
    // 最近一个 `*` 在两个序列里的位置：匹配失败时退回这里，让 `*` 多吞一个字符。
    let mut star: Option<(usize, usize)> = None;
    while next_text < text.len() {
        let expected = pattern.get(next_pattern).copied();
        let actual = text[next_text];
        if expected == Some('*') {
            next_pattern += 1;
            star = Some((next_pattern, next_text));
        } else if expected == Some('?') || expected.is_some_and(|expected| equal(expected, actual))
        {
            next_pattern += 1;
            next_text += 1;
        } else if let Some((pattern_after_star, text_at_star)) = star {
            next_pattern = pattern_after_star;
            next_text = text_at_star + 1;
            star = Some((next_pattern, next_text));
        } else {
            return false;
        }
    }
    pattern[next_pattern..]
        .iter()
        .all(|expected| *expected == '*')
}

/// 路径按 `/` 拆开并去掉空的部分，得到可以逐段比较的形式。
fn path_parts(value: &str) -> Vec<String> {
    value
        .replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
#[path = "../tests/unit/policy/tests.rs"]
mod tests;
