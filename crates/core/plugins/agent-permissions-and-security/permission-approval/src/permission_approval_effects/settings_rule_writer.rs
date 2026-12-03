//! 让“始终允许”把允许规则写入配置文件：复用权限插件里通过配置模块读写规则的实现。
use super::PermissionSettingsWriter;
use crate::contracts::permission_approval::ApprovalError;
use codeagent_plugin_permission::contracts::permission_rules::{PermissionRuleSource, RuleSpec};
use codeagent_plugin_permission::permission_evaluate::write_permission_settings::{
    SettingsPermissionRuleWriter, is_editable_rule_source, rule_source_by_name,
};
use codeagent_plugin_permission::permission_rules::parse_permission_rules::format_permission_rule;
use std::path::PathBuf;
impl PermissionSettingsWriter for SettingsPermissionRuleWriter {
    fn write_permission_rules<'a>(
        &'a self,
        source: &'a str,
        directory: Option<&'a str>,
        rules: Vec<RuleSpec>,
    ) -> crate::contracts::permission_approval::ApprovalFuture<'a, ()> {
        Box::pin(async move {
            let source = rule_source_by_name(source).ok_or_else(|| {
                ApprovalError::InvalidRequest(format!("unknown rule source: {source}"))
            })?;
            if !is_editable_rule_source(source)
                || source == PermissionRuleSource::AdditionalSettings
            {
                return Err(ApprovalError::InvalidRequest(format!(
                    "rule source {source:?} cannot be written"
                )));
            }
            let directory = directory.map(PathBuf::from);
            let mut current = self
                .read_permission_rules(directory.as_deref(), source)
                .await
                .map_err(|error| ApprovalError::StoreFailure(error.to_string()))?;
            for rule in &rules {
                let raw = format_permission_rule(rule).ok_or_else(|| {
                    ApprovalError::InvalidRequest(format!(
                        "rule {} cannot be written to settings",
                        rule.id
                    ))
                })?;
                if !current.allow.iter().any(|existing| existing == &raw) {
                    current.allow.push(raw);
                }
            }
            self.replace_permission_rules(directory.as_deref(), &current)
                .await
                .map_err(|error| ApprovalError::StoreFailure(error.to_string()))?;
            Ok(())
        })
    }
}
