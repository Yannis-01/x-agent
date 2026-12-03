//! 规则加载：启动时写入内置规则和配置里的规则。
use super::evaluate_permission_rules::{process_rule_scope, workspace_rule_scope};
use super::manage_permission_rules::ManagePermissionRules;
use super::parse_permission_rules::parse_permission_rule;
use crate::permission_evaluate::config::PermissionSettings;
use permission_approval_contracts::permission_rules::PermissionRuleSource;
use permission_approval_contracts::{
    permission::DecisionVote,
    permission_rules::{RuleChange, RuleManagement},
};
use std::path::Path;

/// 把内置规则写入进程级作用域。已经有数据时不重复写入。
pub async fn load_builtin_permission_rules(
    rules: &ManagePermissionRules,
) -> Result<(), permission_approval_contracts::permission::PermissionError> {
    let scope = process_rule_scope();
    let existing = rules.get_permission_rules(scope.clone()).await?;
    if !existing.rules.is_empty() {
        return Ok(());
    }
    // 内置规则作为一批加入；逐条转成新增变更。
    let mut changes = Vec::new();
    for rule in super::builtin_permission_rules::builtin_permission_rules() {
        changes.try_reserve(1).map_err(|e| {
            permission_approval_contracts::permission::PermissionError::StoreFailure(e.to_string())
        })?;
        changes.push(RuleChange::Add(rule));
    }
    rules
        .update_permission_rules(scope, existing.revision, changes)
        .await?;
    Ok(())
}

/// 配置里规则在内存中的存放方式：哪些来源的规则来自配置文件。
pub fn from_settings(rule: &permission_approval_contracts::permission_rules::RuleSpec) -> bool {
    !matches!(
        rule.source,
        PermissionRuleSource::CliArg
            | PermissionRuleSource::Command
            | PermissionRuleSource::Session
    )
}

/// 把配置里的规则解析成内存规则。配置模块按分层给出规则时保留每一层的来源，
/// 否则把合并后的规则记为项目本地配置。单条规则解析失败时跳过它，不影响其他规则。
pub fn parse_configured_permission_rules(
    settings: &PermissionSettings,
) -> Vec<permission_approval_contracts::permission_rules::RuleSpec> {
    let mut entries: Vec<(PermissionRuleSource, &str, DecisionVote)> = Vec::new();
    for layer in &settings.rule_layers {
        for (rules, behavior) in [
            (&layer.allow, DecisionVote::Allow),
            (&layer.deny, DecisionVote::Deny),
            (&layer.ask, DecisionVote::Ask),
        ] {
            for raw in rules {
                entries.push((layer.source, raw.as_str(), behavior));
            }
        }
    }
    if entries.is_empty() {
        for (rules, behavior) in [
            (settings.allow_rules.as_slice(), DecisionVote::Allow),
            (settings.deny_rules.as_slice(), DecisionVote::Deny),
            (settings.ask_rules.as_slice(), DecisionVote::Ask),
        ] {
            for raw in rules {
                entries.push((PermissionRuleSource::LocalSettings, raw.as_str(), behavior));
            }
        }
    }
    entries
        .into_iter()
        .filter_map(|(source, raw, behavior)| parse_permission_rule(raw, behavior, source).ok())
        .collect()
}

/// 让工作目录作用域里来自配置的规则与配置保持一致：以配置为准替换它们，
/// 运行时追加的规则（斜杠命令、会话授权）保持不变。返回是否有变化。
pub async fn sync_configured_permission_rules(
    rules: &ManagePermissionRules,
    settings: &PermissionSettings,
    working_directory: Option<&Path>,
) -> Result<bool, permission_approval_contracts::permission::PermissionError> {
    let working_directory = working_directory.and_then(|p| p.to_str()).unwrap_or("");
    let scope = workspace_rule_scope(working_directory);
    let existing = rules.get_permission_rules(scope.clone()).await?;
    let desired = parse_configured_permission_rules(settings);
    let from_settings_count = existing
        .rules
        .iter()
        .filter(|rule| from_settings(rule))
        .count();
    // 配置里的规则和内存里来自配置的规则完全一致时不写入，避免反复发出规则变更通知。
    let unchanged = from_settings_count == desired.len()
        && desired.iter().all(|rule| existing.rules.contains(rule));
    if unchanged {
        return Ok(false);
    }
    let mut changes: Vec<RuleChange> = existing
        .rules
        .iter()
        .filter(|rule| from_settings(rule))
        .map(|rule| RuleChange::Remove(rule.id.clone()))
        .collect();
    for rule in desired {
        changes.push(RuleChange::Add(rule));
    }
    rules
        .update_permission_rules(scope, existing.revision, changes)
        .await?;
    Ok(true)
}

/// 启动时把配置里的规则加载到工作目录作用域。
pub async fn load_configured_permission_rules(
    rules: &ManagePermissionRules,
    settings: &PermissionSettings,
    working_directory: Option<&Path>,
) -> Result<(), permission_approval_contracts::permission::PermissionError> {
    sync_configured_permission_rules(rules, settings, working_directory)
        .await
        .map(|_| ())
}
