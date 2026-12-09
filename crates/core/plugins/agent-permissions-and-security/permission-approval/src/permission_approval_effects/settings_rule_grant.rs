//! “始终允许”的效果之一：把允许规则写入配置文件，并立即刷新内存里的规则。
//! 两步都由权限插件的规则编辑服务完成；这里只把审批计划里确定的规则交给它。
use super::{authorize_scope, invalid, scope, version};
use crate::contracts::permission_approval::*;
use codeagent_plugin_permission::contracts::permission::DecisionVote;
use codeagent_plugin_permission::contracts::permission_rules::{
    AddPermissionRuleRequest, EditPermissionRules, RuleBehavior, RuleSpec,
};
use codeagent_plugin_permission::contracts::services::permission_rules::EditPermissionRulesService;
use codeagent_plugin_permission::permission_evaluate::write_permission_settings::rule_source_by_name;
use codeagent_plugin_permission::permission_rules::parse_permission_rules::rule_value_of;
use cordis_plugin_sdk::Context;
use serde_json::{Value, json};

/// 把审批请求里确定的允许规则写入配置文件，并让内存里的规则立即生效。
pub struct SettingsRuleGrantEffect {
    // 规则编辑服务可用时保存的上下文；执行时再从上下文取服务。
    context: Option<Context>,
}
impl SettingsRuleGrantEffect {
    /// 规则编辑服务可用时传入上下文；否则本次批准仍然有效，但规则不会写入。
    pub fn new(context: Option<Context>) -> Self {
        Self { context }
    }
}
/// 计划里确定的规则、写入的配置来源和目标目录。
struct PlannedRules {
    rules: Vec<RuleSpec>,
    source: String,
    directory: Option<String>,
}

fn rules(plan: &AlwaysAuthorizationPlan) -> Result<PlannedRules, ApprovalError> {
    let rules: Vec<RuleSpec> =
        serde_json::from_value(plan.parameters.get("rules").cloned().ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
    let source = plan
        .parameters
        .get("source")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(invalid)?
        .to_owned();
    let directory = plan
        .parameters
        .get("directory")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if rules.is_empty() || rules.iter().any(|r| r.behavior != DecisionVote::Allow) {
        return Err(invalid());
    }
    Ok(PlannedRules {
        rules,
        source,
        directory,
    })
}

impl ApprovalEffectHandler for SettingsRuleGrantEffect {
    fn descriptor(&self) -> ApprovalEffectDescriptor {
        ApprovalEffectDescriptor {
            handler_id: "settings_rule_grant".into(),
            plan_schema: "settings-rule-grant/v1".into(),
        }
    }
    fn validate<'a>(
        &'a self,
        p: &'a AlwaysAuthorizationPlan,
        r: &'a CreateAskRequest,
    ) -> ApprovalFuture<'a, ValidatedEffectPlan> {
        Box::pin(async move {
            if p.handler_id != "settings_rule_grant" || p.plan_schema != "settings-rule-grant/v1" {
                return Err(invalid());
            }
            authorize_scope(&scope(p)?, r)?;
            version(p)?;
            let planned = rules(p)?;
            // 写入之前确认来源可写、每条规则都能写成配置文件的格式。
            rule_source_by_name(&planned.source).ok_or_else(invalid)?;
            planned
                .rules
                .iter()
                .map(rule_value_of)
                .collect::<Option<Vec<_>>>()
                .ok_or_else(invalid)?;
            Ok(p.clone())
        })
    }
    fn apply<'a>(
        &'a self,
        _id: String,
        p: &'a ValidatedEffectPlan,
        signal: EffectSignal,
    ) -> ApprovalFuture<'a, EffectApplyOutcome> {
        Box::pin(async move {
            if signal.is_cancelled() {
                return Ok(EffectApplyOutcome::NotApplied(
                    "cancelled before writing settings".into(),
                ));
            }
            let PlannedRules {
                rules,
                source,
                directory,
            } = rules(p)?;
            let Some(context) = &self.context else {
                // 规则编辑服务还没有接入：本次批准仍然有效，长期授权记为未生效。
                return Ok(EffectApplyOutcome::NotApplied(
                    "规则编辑服务尚未接入".into(),
                ));
            };
            let editor = match context.get::<EditPermissionRulesService>() {
                Ok(editor) => editor,
                Err(error) => {
                    return Ok(EffectApplyOutcome::NotApplied(format!(
                        "规则编辑服务不可用: {error}"
                    )));
                }
            };
            let source = rule_source_by_name(&source).ok_or_else(invalid)?;
            let mut written = Vec::new();
            for rule in rules {
                let request = AddPermissionRuleRequest {
                    source,
                    behavior: RuleBehavior::from(rule.behavior),
                    rule_value: rule_value_of(&rule).ok_or_else(invalid)?,
                    directory: directory.clone(),
                    workspace: None,
                    session_id: None,
                };
                // 规则编辑服务先写配置文件，再刷新内存里的规则。
                match editor
                    .call_async(|s, _| async move { s.add_permission_rule(request).await })
                    .await
                {
                    Ok(Ok(receipt)) => written.push(json!({"rawRuleString": receipt.rule.raw_rule_string})),
                    Ok(Err(error)) if matches!(error, codeagent_plugin_permission::contracts::permission::PermissionError::StoreFailure(_)) => {
                        return Ok(EffectApplyOutcome::OutcomeUnknown(error.to_string()))
                    }
                    Ok(Err(error)) => return Ok(EffectApplyOutcome::NotApplied(error.to_string())),
                    // 调用已经发出但没有得到结果：规则可能已经写入。
                    Err(error) => return Ok(EffectApplyOutcome::OutcomeUnknown(error.to_string())),
                }
            }
            Ok(EffectApplyOutcome::Applied(
                json!({"source": codeagent_plugin_permission::permission_evaluate::write_permission_settings::rule_source_name(source), "directory": directory, "rules": written}),
            ))
        })
    }
}
