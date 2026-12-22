//! 运行级规则的登记：规则只保存在内存里，按会话和运行隔离，运行结束后由权限插件删除。
//!
//! 技能或命令在文件头声明的 `allowed-tools`、`disallowed-tools` 经这里登记后，只对
//! 这次运行内的工具调用生效。登记方不需要也不能在运行结束后自己清理。

use crate::contracts::permission::{DecisionVote, EvaluationScope, PermissionError};
use crate::contracts::permission_rules::{
    PermissionRuleSource, RuleChange, RuleManagement, RuleSpec,
};
use crate::permission_rules::manage_permission_rules::run_rule_scope;
use crate::permission_rules::parse_permission_rules::parse_permission_rule;
use permission_contracts::{
    ApplyRunPermissionRules, BoxFuture, RunPermissionRules, RunRulesError, RunRulesReceipt,
};
use std::sync::Arc;

/// 有并发修改导致版本冲突时，重新读取后再试的次数。
const RETRIES: usize = 16;

/// 向运行登记规则的实现，使用权限插件自己的规则存储。
pub struct ApplyRunRules {
    rules: Arc<dyn RuleManagement>,
}

impl ApplyRunRules {
    /// 创建登记入口，使用权限插件自己的规则存储。
    pub fn new(rules: Arc<dyn RuleManagement>) -> Self {
        Self { rules }
    }

    /// 把原始写法解析成规则；写法无效的条目跳过，不记规则原文。
    fn compile(entries: &[(&String, DecisionVote)], skipped: &mut usize) -> Vec<RuleSpec> {
        let mut specs: Vec<RuleSpec> = entries
            .iter()
            .filter_map(|(raw, behavior)| {
                match parse_permission_rule(raw, *behavior, PermissionRuleSource::Command) {
                    Ok(spec) => Some(spec),
                    Err(_) => {
                        *skipped += 1;
                        agent_telemetry::event!(Warn, "run_permission_rule_skipped");
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            error_type = "invalid_rule",
                            "run_permission_rule_skipped"
                        );
                        None
                    }
                }
            })
            .collect();
        // 同一条规则只能有一种行为。拒绝优先于允许：同名的拒绝规则保留，允许规则丢弃。
        let denied: Vec<String> = specs
            .iter()
            .filter(|spec| spec.behavior == DecisionVote::Deny)
            .map(|spec| spec.id.clone())
            .collect();
        specs.retain(|spec| spec.behavior == DecisionVote::Deny || !denied.contains(&spec.id));
        specs
    }

    /// 在当前版本上登记规则，返回实际新增或更新的条数。
    async fn apply(
        &self,
        scope: EvaluationScope,
        specs: &[RuleSpec],
    ) -> Result<usize, PermissionError> {
        for _ in 0..RETRIES {
            let view = self.rules.get_permission_rules(scope.clone()).await?;
            let mut batch = Vec::with_capacity(specs.len());
            for spec in specs {
                match view.rules.iter().find(|rule| rule.id == spec.id) {
                    Some(existing) if existing.behavior == spec.behavior => {}
                    Some(_) => batch.push(RuleChange::Update(spec.clone())),
                    None => batch.push(RuleChange::Add(spec.clone())),
                }
            }
            if batch.is_empty() {
                return Ok(0);
            }
            let count = batch.len();
            match self
                .rules
                .update_permission_rules(scope.clone(), view.revision, batch)
                .await
            {
                Ok(_) => return Ok(count),
                Err(PermissionError::RevisionConflict) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(PermissionError::RevisionConflict)
    }
}

impl ApplyRunPermissionRules for ApplyRunRules {
    fn apply_run_permission_rules<'a>(
        &'a self,
        rules: RunPermissionRules,
    ) -> BoxFuture<'a, Result<RunRulesReceipt, RunRulesError>> {
        Box::pin(async move {
            if rules.session.trim().is_empty() || rules.run.trim().is_empty() {
                return Err(RunRulesError::InvalidRequest(
                    "session and run must not be empty".into(),
                ));
            }
            let mut skipped = 0usize;
            let entries = rules
                .allow
                .iter()
                .map(|raw| (raw, DecisionVote::Allow))
                .chain(rules.deny.iter().map(|raw| (raw, DecisionVote::Deny)))
                .collect::<Vec<_>>();
            let specs = Self::compile(&entries, &mut skipped);
            let applied = if specs.is_empty() {
                0
            } else {
                self.apply(run_rule_scope(&rules.session, &rules.run), &specs)
                    .await
                    .map_err(|error| RunRulesError::Unavailable(error.to_string()))?
            };
            Ok(RunRulesReceipt { applied, skipped })
        })
    }
}
