//! 应用声明式 hook `updatedPermissions`：按 destination/type 路由到规则编辑（持久化/session）
//! 与会话模式切换。共享端口在 permission-contracts，其他插件不依赖本实现。
use crate::contracts::permission::{ManageSessionPermissionMode, ModeSelection};
use crate::contracts::permission_rules::{
    AddPermissionRuleRequest, DeletePermissionRuleRequest, EditPermissionRules,
    PermissionRuleSource, PermissionRuleValue, RuleBehavior, RulesOfSource,
};
use crate::permission_evaluate::SessionPermissionMode;
use crate::permission_evaluate::write_additional_directories::SettingsAdditionalDirectoryWriter;
use crate::permission_evaluate::write_permission_settings::SettingsPermissionRuleWriter;
use permission_contracts::{ApplyPermissionUpdates, PermissionUpdatesError};
use serde_json::Value;
use std::sync::Arc;

/// `updatedPermissions` 的应用实现。
pub struct PermissionUpdatesApplier {
    rules: Arc<dyn EditPermissionRules>,
    sessions: Arc<SessionPermissionMode>,
    directories: Option<Arc<SettingsAdditionalDirectoryWriter>>,
    settings: Option<Arc<SettingsPermissionRuleWriter>>,
}

impl PermissionUpdatesApplier {
    /// 规则编辑入口（含 session 路由）与会话模式状态。
    pub fn new(
        rules: Arc<dyn EditPermissionRules>,
        sessions: Arc<SessionPermissionMode>,
        directories: Option<Arc<SettingsAdditionalDirectoryWriter>>,
        settings: Option<Arc<SettingsPermissionRuleWriter>>,
    ) -> Self {
        Self {
            rules,
            sessions,
            directories,
            settings,
        }
    }
}

impl ApplyPermissionUpdates for PermissionUpdatesApplier {
    fn apply_permission_updates<'a>(
        &'a self,
        session_id: &'a str,
        cwd: &'a str,
        updates: &'a Value,
    ) -> permission_contracts::BoxFuture<'a, Result<(), PermissionUpdatesError>> {
        Box::pin(async move {
            let Some(list) = updates.as_array() else {
                return Ok(());
            };
            for update in list {
                let kind = update.get("type").and_then(Value::as_str).unwrap_or("");
                let destination = update
                    .get("destination")
                    .and_then(Value::as_str)
                    .unwrap_or("session");
                let source = match destination {
                    "session" => PermissionRuleSource::Session,
                    "userSettings" => PermissionRuleSource::UserSettings,
                    "projectSettings" => PermissionRuleSource::ProjectSettings,
                    "localSettings" => PermissionRuleSource::LocalSettings,
                    other => {
                        return Err(PermissionUpdatesError::Unsupported(format!(
                            "destination {other}"
                        )));
                    }
                };
                let session =
                    matches!(source, PermissionRuleSource::Session).then(|| session_id.to_owned());
                let behavior = match update.get("behavior").and_then(Value::as_str) {
                    Some("deny") => RuleBehavior::Deny,
                    Some("ask") => RuleBehavior::Ask,
                    _ => RuleBehavior::Allow,
                };
                match kind {
                    "addRules" | "removeRules" => {
                        let Some(rules) = update.get("rules").and_then(Value::as_array) else {
                            continue;
                        };
                        for rule in rules {
                            let Some(tool_name) = rule.get("toolName").and_then(Value::as_str)
                            else {
                                continue;
                            };
                            let rule_value = PermissionRuleValue {
                                tool_name: tool_name.to_owned(),
                                rule_content: rule
                                    .get("ruleContent")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                            };
                            let directory = Some(cwd.to_owned());
                            let result = if kind == "addRules" {
                                self.rules
                                    .add_permission_rule(AddPermissionRuleRequest {
                                        source,
                                        behavior,
                                        rule_value,
                                        directory,
                                        workspace: None,
                                        session_id: session.clone(),
                                    })
                                    .await
                                    .map(|_| ())
                            } else {
                                self.rules
                                    .delete_permission_rule(DeletePermissionRuleRequest {
                                        source,
                                        behavior,
                                        raw_rule_string: rule_value.raw_rule(),
                                        directory,
                                        workspace: None,
                                        session_id: session.clone(),
                                    })
                                    .await
                                    .map(|_| ())
                            };
                            result.map_err(|error| {
                                PermissionUpdatesError::Failed(format!("{error:?}"))
                            })?;
                        }
                    }
                    "setMode" => {
                        let Some(mode) = update.get("mode").and_then(Value::as_str) else {
                            continue;
                        };
                        if !matches!(source, PermissionRuleSource::Session) {
                            // 持久化模式切换写入 permissions.defaultMode；bypassPermissions 只能
                            // 按会话生效，不允许写进配置。
                            if mode == "bypassPermissions" {
                                return Err(PermissionUpdatesError::Unsupported(
                                    "persisting bypassPermissions".into(),
                                ));
                            }
                            let Some(settings) = &self.settings else {
                                return Err(PermissionUpdatesError::Unsupported(
                                    "persistent setMode without settings".into(),
                                ));
                            };
                            settings
                                .write_default_mode(Some(std::path::Path::new(cwd)), mode)
                                .await
                                .map_err(|error| {
                                    PermissionUpdatesError::Failed(format!("{error:?}"))
                                })?;
                            continue;
                        }
                        self.sessions
                            .set_session_permission_mode(ModeSelection::new(session_id, mode))
                            .await
                            .map_err(|error| {
                                PermissionUpdatesError::Failed(format!("{error:?}"))
                            })?;
                    }
                    "replaceRules" => {
                        let rules = update.get("rules").and_then(Value::as_array);
                        let rules = RulesOfSource {
                            source,
                            allow: rules_of(rules, "allow"),
                            deny: rules_of(rules, "deny"),
                            ask: rules_of(rules, "ask"),
                        };
                        self.rules
                            .replace_permission_rules(
                                rules,
                                session.clone().or_else(|| Some(cwd.to_owned())),
                            )
                            .await
                            .map_err(|error| {
                                PermissionUpdatesError::Failed(format!("{error:?}"))
                            })?;
                    }
                    "addDirectories" | "removeDirectories" => {
                        let Some(writer) = &self.directories else {
                            return Err(PermissionUpdatesError::Unsupported(
                                "directory updates without settings".into(),
                            ));
                        };
                        let Some(list) = update.get("directories").and_then(Value::as_array) else {
                            continue;
                        };
                        for directory in list {
                            let Some(path) = directory.as_str() else {
                                continue;
                            };
                            let path = std::path::Path::new(path);
                            let result = if kind == "addDirectories" {
                                writer.add(Some(std::path::Path::new(cwd)), path).await
                            } else {
                                writer.remove(Some(std::path::Path::new(cwd)), path).await
                            };
                            result.map_err(|error| {
                                PermissionUpdatesError::Failed(format!("{error:?}"))
                            })?;
                        }
                    }
                    other => {
                        return Err(PermissionUpdatesError::Unsupported(format!("type {other}")));
                    }
                }
            }
            Ok(())
        })
    }
}

/// 从 `replaceRules` 的规则数组里取出某个行为的原始规则字符串；数组按 `behavior` 分组时
/// 每一项形如 `{"behavior":"allow","rules":[...]}`，平铺时直接取 `ruleContent`/`toolName`。
fn rules_of(rules: Option<&Vec<Value>>, behavior: &str) -> Vec<String> {
    let Some(rules) = rules else {
        return Vec::new();
    };
    rules
        .iter()
        .filter(|rule| rule.get("behavior").and_then(Value::as_str) == Some(behavior))
        .filter_map(|rule| rule.get("rules"))
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|rule| rule.as_str().map(str::to_owned))
        .collect()
}
