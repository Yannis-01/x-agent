//! 规则加载：启动时写入内置规则和配置里的规则。
use super::evaluate_permission_rules::{process_rule_scope, workspace_rule_scope};
use super::manage_permission_rules::ManagePermissionRules;
use super::parse_permission_rules::parse_permission_rule;
use crate::permission_evaluate::config::PermissionSettings;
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

/// 从配置里取出 permissions.allow / deny / ask，解析后写入工作区级作用域。
/// 规则来源按项目本地配置记录；按来源区分需要配置模块提供分层读取，接入后再调整。
pub async fn load_configured_permission_rules(
    rules: &ManagePermissionRules,
    settings: &PermissionSettings,
    working_directory: Option<&Path>,
) -> Result<(), permission_approval_contracts::permission::PermissionError> {
    let working_directory = working_directory.and_then(|p| p.to_str()).unwrap_or("");
    let scope = workspace_rule_scope(working_directory);
    let existing = rules.get_permission_rules(scope.clone()).await?;
    let mut changes = Vec::new();
    for (raw, behavior) in settings
        .allow_rules
        .iter()
        .map(|raw| (raw, DecisionVote::Allow))
        .chain(
            settings
                .deny_rules
                .iter()
                .map(|raw| (raw, DecisionVote::Deny)),
        )
        .chain(
            settings
                .ask_rules
                .iter()
                .map(|raw| (raw, DecisionVote::Ask)),
        )
    {
        let rule = parse_permission_rule(
            raw,
            behavior,
            permission_approval_contracts::permission_rules::PermissionRuleSource::LocalSettings,
        )?;
        changes.try_reserve(1).map_err(|e| {
            permission_approval_contracts::permission::PermissionError::StoreFailure(e.to_string())
        })?;
        changes.push(RuleChange::Add(rule));
    }
    if changes.is_empty() {
        return Ok(());
    }
    rules
        .update_permission_rules(scope, existing.revision, changes)
        .await?;
    Ok(())
}
