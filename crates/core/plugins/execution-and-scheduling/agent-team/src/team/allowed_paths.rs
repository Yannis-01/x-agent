//! 团队允许路径的归一化与规则模板生成。
//!
//! 路径同时承担审计与权限两个用途：档案里保存归一化后的路径与能力，派生成员时再把能力
//! 翻译成会话级规则。相对路径按团队工作目录展开；没有工作目录时保留原文，等应用规则时
//! 再尝试一次，绝不猜一个本机目录。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use agent_team_contracts::team::{AllowedPath, PathCapability};
use chrono::{DateTime, Utc};

/// 一条待写入会话规则的模板。
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct SessionRuleTemplate {
    /// 规则工具名。
    pub tool: &'static str,
    /// 规则内容（目录加 `/**`）。
    pub content: String,
}

/// 归一化建队请求里的允许路径：展开相对路径、按路径合并能力并去重。
///
/// 空路径被丢弃；能力集合为空时保留该路径条目（只作为审计记录，不产生规则）。
pub(crate) fn normalize(
    requested: Vec<AllowedPath>,
    cwd: Option<&Path>,
    added_by: &str,
    added_at: DateTime<Utc>,
) -> Vec<AllowedPath> {
    let mut by_path: BTreeMap<String, BTreeSet<PathCapability>> = BTreeMap::new();
    for allowed in requested {
        let path = normalize_path(&allowed.path, cwd);
        if path.is_empty() {
            continue;
        }
        by_path
            .entry(path)
            .or_default()
            .extend(allowed.capabilities);
    }
    by_path
        .into_iter()
        .map(|(path, capabilities)| AllowedPath {
            path,
            capabilities: capabilities.into_iter().collect(),
            added_by: added_by.to_owned(),
            added_at: Some(added_at),
        })
        .collect()
}

/// 把一条允许路径翻译成去重后的规则模板。
///
/// `Edit` 同时生成 `Edit` 与 `Write` 两条规则；相对路径在 `cwd` 存在时展开，否则不产生规则。
pub(crate) fn rules_for(allowed: &AllowedPath, cwd: Option<&Path>) -> Vec<SessionRuleTemplate> {
    let Some(pattern) = path_pattern(&allowed.path, cwd) else {
        return Vec::new();
    };
    let mut rules = BTreeSet::new();
    for capability in &allowed.capabilities {
        match capability {
            PathCapability::Read => {
                rules.insert(SessionRuleTemplate {
                    tool: "Read",
                    content: pattern.clone(),
                });
            }
            PathCapability::Edit => {
                rules.insert(SessionRuleTemplate {
                    tool: "Edit",
                    content: pattern.clone(),
                });
                rules.insert(SessionRuleTemplate {
                    tool: "Write",
                    content: pattern.clone(),
                });
            }
            PathCapability::Write => {
                rules.insert(SessionRuleTemplate {
                    tool: "Write",
                    content: pattern.clone(),
                });
            }
        }
    }
    rules.into_iter().collect()
}

/// 归一化单个路径；没有工作目录时把相对路径保留为去分隔符的原文。
fn normalize_path(raw: &str, cwd: Option<&Path>) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let candidate = Path::new(raw);
    let full = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else if let Some(cwd) = cwd {
        cwd.join(candidate)
    } else {
        return raw.replace('\\', "/");
    };
    trim_trailing_separator(full.to_string_lossy().replace('\\', "/"))
}

/// 生成目录匹配模式：绝对目录 + `/**`；相对路径没有工作目录时返回 `None`。
fn path_pattern(raw: &str, cwd: Option<&Path>) -> Option<String> {
    let normalized = normalize_path(raw, cwd);
    if normalized.is_empty() || !Path::new(&normalized).is_absolute() {
        return None;
    }
    Some(format!("{normalized}/**"))
}

/// 去掉末尾分隔符；根路径保留一个。
fn trim_trailing_separator(path: String) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/allowed_paths/tests.rs"]
mod tests;
