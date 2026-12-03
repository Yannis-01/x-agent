//! “始终允许”的第三种效果：把允许规则写入配置文件。
//! 写入配置要通过配置插件完成；配置插件的写入方法提供之前，通过可替换的写入入口接入。
use super::{authorize_scope, invalid, scope, version};
use crate::contracts::permission_approval::*;
use codeagent_plugin_permission::contracts::permission_rules::RuleSpec;
use serde_json::{Value, json};
use std::sync::Arc;

/// 把允许规则写入配置的入口。
/// TODO(配置写入接入)：配置模块已有 SettingsWriter，待由插件装配提供基于它的实现；接通前“始终允许”的批准有效，但规则不会写进配置文件。
pub trait PermissionSettingsWriter: Send + Sync {
    /// 把规则追加到指定来源的配置里；directory 是配置所属的工作目录。
    fn write_permission_rules<'a>(
        &'a self,
        source: &'a str,
        directory: Option<&'a str>,
        rules: Vec<RuleSpec>,
    ) -> ApprovalFuture<'a, ()>;
}

/// 把审批请求里确定的允许规则写入配置文件。
pub struct SettingsRuleGrantEffect {
    writer: Option<Arc<dyn PermissionSettingsWriter>>,
}
impl SettingsRuleGrantEffect {
    /// 使用可选的写入入口创建。
    pub fn new(writer: Option<Arc<dyn PermissionSettingsWriter>>) -> Self {
        Self { writer }
    }
}
fn rules(
    plan: &AlwaysAuthorizationPlan,
) -> Result<(Vec<RuleSpec>, String, Option<String>), ApprovalError> {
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
    if rules.is_empty()
        || rules.iter().any(|r| {
            r.behavior != codeagent_plugin_permission::contracts::permission::DecisionVote::Allow
        })
    {
        return Err(invalid());
    }
    Ok((rules, source, directory))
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
            rules(p)?;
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
            let (rules, source, directory) = rules(p)?;
            let Some(writer) = &self.writer else {
                // 写入入口还没有接通：本次批准仍然有效，长期授权记为未生效。
                return Ok(EffectApplyOutcome::NotApplied(
                    "写入配置的方法尚未接通".into(),
                ));
            };
            match writer
                .write_permission_rules(&source, directory.as_deref(), rules)
                .await
            {
                Ok(()) => Ok(EffectApplyOutcome::Applied(
                    json!({ "source": source, "directory": directory }),
                )),
                Err(ApprovalError::StoreFailure(reason)) => {
                    Ok(EffectApplyOutcome::OutcomeUnknown(reason))
                }
                Err(error) => Ok(EffectApplyOutcome::NotApplied(error.to_string())),
            }
        })
    }
}
