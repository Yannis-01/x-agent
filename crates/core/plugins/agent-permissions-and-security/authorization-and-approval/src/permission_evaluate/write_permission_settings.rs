//! 通过配置模块读写某个配置来源里的权限规则（permissions.allow / deny / ask）。
//! 规则的增删改都落在配置文件里，再由配置变更通知或调用方重新加载到内存。
use crate::permission_approval_effects::PermissionSettingsWriter;
use crate::permission_rules::parse_permission_rules::{
    format_permission_rule, parse_permission_rule,
};
use configuration_and_feature_flags_contracts::services::{SettingsProvider, SettingsWriter};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, SettingsEdit, SettingsValue, WorkspaceBinding, WritableSource,
};
use permission_approval_contracts::permission::{DecisionVote, PermissionError};
use permission_approval_contracts::permission_approval::ApprovalError;
use permission_approval_contracts::permission_rules::{
    EditPermissionRuleRequest, PermissionRuleSource, PermissionRulesOfSource, RuleSpec,
};
use std::path::{Path, PathBuf};

/// 读取或写入配置时使用的工作目录；没有指定时用当前进程目录。
pub fn settings_directory(directory: Option<&Path>) -> PathBuf {
    directory
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default()
}

/// 把配置模块的配置分层对应到权限规则的来源。
pub fn rule_source_of_config(source: ConfigSource) -> PermissionRuleSource {
    match source {
        ConfigSource::User | ConfigSource::UserLocal => PermissionRuleSource::UserSettings,
        ConfigSource::Additional => PermissionRuleSource::AdditionalSettings,
        ConfigSource::Project => PermissionRuleSource::ProjectSettings,
        ConfigSource::Local => PermissionRuleSource::LocalSettings,
        ConfigSource::Flag | ConfigSource::Plugin => PermissionRuleSource::FlagSettings,
    }
}

/// 规则来源对应的配置分层；内置、命令行、斜杠命令和会话里的规则不来自配置文件。
pub fn config_source_of(source: PermissionRuleSource) -> Option<ConfigSource> {
    match source {
        PermissionRuleSource::UserSettings => Some(ConfigSource::User),
        PermissionRuleSource::AdditionalSettings => Some(ConfigSource::Additional),
        PermissionRuleSource::ProjectSettings => Some(ConfigSource::Project),
        PermissionRuleSource::LocalSettings => Some(ConfigSource::Local),
        PermissionRuleSource::FlagSettings => Some(ConfigSource::Flag),
        PermissionRuleSource::CliArg
        | PermissionRuleSource::Command
        | PermissionRuleSource::Session
        | PermissionRuleSource::Builtin => None,
    }
}

/// 用户可以通过接口增删规则的来源。
/// TODO(规则来源)：设计稿里 additionalSettings 也可编辑，但配置模块目前不提供写它的入口，接通后放开。
pub fn is_editable_rule_source(source: PermissionRuleSource) -> bool {
    matches!(
        source,
        PermissionRuleSource::UserSettings
            | PermissionRuleSource::ProjectSettings
            | PermissionRuleSource::LocalSettings
    )
}

/// 三种规则行为在配置里的键名。
pub fn settings_key(behavior: DecisionVote) -> &'static str {
    match behavior {
        DecisionVote::Allow => "allow",
        DecisionVote::Deny => "deny",
        DecisionVote::Ask | DecisionVote::Abstain => "ask",
    }
}

/// 用来源的序列化名称查找规则来源。
pub fn rule_source_by_name(name: &str) -> Option<PermissionRuleSource> {
    match name {
        "userSettings" => Some(PermissionRuleSource::UserSettings),
        "additionalSettings" => Some(PermissionRuleSource::AdditionalSettings),
        "projectSettings" => Some(PermissionRuleSource::ProjectSettings),
        "localSettings" => Some(PermissionRuleSource::LocalSettings),
        "flagSettings" => Some(PermissionRuleSource::FlagSettings),
        "cliArg" => Some(PermissionRuleSource::CliArg),
        "command" => Some(PermissionRuleSource::Command),
        "session" => Some(PermissionRuleSource::Session),
        "builtin" => Some(PermissionRuleSource::Builtin),
        _ => None,
    }
}

fn strings(value: &serde_json::Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn store_error(error: impl std::fmt::Display) -> PermissionError {
    PermissionError::StoreFailure(error.to_string())
}

/// 通过配置模块读取和写入权限规则。
pub struct SettingsPermissionRuleWriter {
    provider: SettingsProvider,
    writer: SettingsWriter,
}

impl SettingsPermissionRuleWriter {
    /// 使用配置模块发布的读写服务创建。
    pub fn new(provider: SettingsProvider, writer: SettingsWriter) -> Self {
        Self { provider, writer }
    }

    async fn bind(
        &self,
        directory: Option<&Path>,
    ) -> Result<configuration_and_feature_flags_contracts::services::BoundWorkspace, PermissionError>
    {
        let directory = settings_directory(directory);
        self.provider
            .bind_workspace(WorkspaceBinding {
                root: directory.clone(),
                directory,
                enabled_sources: None,
                flag_document: None,
            })
            .await
            .map_err(store_error)
    }

    /// 读取某个来源在指定工作目录下的规则原始字符串。
    pub async fn read_permission_rules(
        &self,
        directory: Option<&Path>,
        source: PermissionRuleSource,
    ) -> Result<PermissionRulesOfSource, PermissionError> {
        let config_source = config_source_of(source).ok_or_else(|| {
            PermissionError::InvalidRequest(format!("source {source:?} is not stored in settings"))
        })?;
        let workspace = self.bind(directory).await?;
        let read = self
            .provider
            .read_config(&workspace, Some(config_source))
            .await
            .map_err(store_error)?;
        let ConfigRead::Layer(view) = read else {
            return Ok(PermissionRulesOfSource {
                source,
                ..Default::default()
            });
        };
        let Some(values) = view.layer.values else {
            return Ok(PermissionRulesOfSource {
                source,
                ..Default::default()
            });
        };
        let value = serde_json::to_value(&values).map_err(store_error)?;
        let permissions = value.get("permissions").cloned().unwrap_or_default();
        Ok(PermissionRulesOfSource {
            source,
            allow: strings(&permissions, "allow"),
            deny: strings(&permissions, "deny"),
            ask: strings(&permissions, "ask"),
        })
    }

    /// 把某个来源的三组规则整体写入配置。返回这次是否有写入。
    pub async fn replace_permission_rules(
        &self,
        directory: Option<&Path>,
        rules: &PermissionRulesOfSource,
    ) -> Result<bool, PermissionError> {
        let config_source = config_source_of(rules.source).ok_or_else(|| {
            PermissionError::InvalidRequest(format!(
                "source {:?} is not stored in settings",
                rules.source
            ))
        })?;
        let writable = match config_source {
            ConfigSource::User => WritableSource::User,
            ConfigSource::Project => WritableSource::Project,
            ConfigSource::Local => WritableSource::Local,
            _ => {
                return Err(PermissionError::InvalidRequest(format!(
                    "source {:?} cannot be written",
                    rules.source
                )));
            }
        };
        let workspace = self.bind(directory).await?;
        let read = self
            .provider
            .read_config(&workspace, Some(config_source))
            .await
            .map_err(store_error)?;
        let ConfigRead::Layer(view) = read else {
            return Err(PermissionError::StoreFailure(
                "settings layer is not readable".into(),
            ));
        };
        let hash = view
            .layer
            .hash
            .ok_or_else(|| PermissionError::StoreFailure("settings layer has no hash".into()))?;
        let edits = [
            ("allow", &rules.allow),
            ("deny", &rules.deny),
            ("ask", &rules.ask),
        ]
        .into_iter()
        .map(|(key, list)| SettingsEdit::Set {
            path: format!("permissions.{key}"),
            value: SettingsValue::from(serde_json::json!(list)),
        })
        .collect();
        let result = self
            .writer
            .write_fields(
                &workspace,
                configuration_and_feature_flags_contracts::settings::WriteFields::edits(
                    writable, hash, edits,
                ),
            )
            .await
            .map_err(store_error)?;
        Ok(result.changed)
    }

    /// 向可编辑来源追加一条规则；已经存在时不重复写入。
    pub async fn add_permission_rule(
        &self,
        request: EditPermissionRuleRequest,
    ) -> Result<(), PermissionError> {
        let EditPermissionRuleRequest {
            source,
            behavior,
            raw_rule,
            directory,
        } = request;
        if !is_editable_rule_source(source) {
            return Err(PermissionError::InvalidRequest(format!(
                "source {source:?} is read-only"
            )));
        }
        // 先确认规则能被解析，格式错误的规则不写入配置。
        parse_permission_rule(&raw_rule, behavior, source)?;
        let directory = directory.map(PathBuf::from);
        let mut current = self
            .read_permission_rules(directory.as_deref(), source)
            .await?;
        let list = match behavior {
            DecisionVote::Allow => &mut current.allow,
            DecisionVote::Deny => &mut current.deny,
            DecisionVote::Ask | DecisionVote::Abstain => &mut current.ask,
        };
        if list.iter().any(|rule| rule == &raw_rule) {
            return Ok(());
        }
        list.push(raw_rule);
        self.replace_permission_rules(directory.as_deref(), &current)
            .await?;
        Ok(())
    }

    /// 从可编辑来源删除一条规则，按原始字符串精确匹配。
    pub async fn delete_permission_rule(
        &self,
        request: EditPermissionRuleRequest,
    ) -> Result<(), PermissionError> {
        let EditPermissionRuleRequest {
            source,
            behavior,
            raw_rule,
            directory,
        } = request;
        if !is_editable_rule_source(source) {
            return Err(PermissionError::InvalidRequest(format!(
                "source {source:?} is read-only"
            )));
        }
        let directory = directory.map(PathBuf::from);
        let mut current = self
            .read_permission_rules(directory.as_deref(), source)
            .await?;
        let list = match behavior {
            DecisionVote::Allow => &mut current.allow,
            DecisionVote::Deny => &mut current.deny,
            DecisionVote::Ask | DecisionVote::Abstain => &mut current.ask,
        };
        let before = list.len();
        list.retain(|rule| rule != &raw_rule);
        if list.len() == before {
            return Err(PermissionError::RuleNotFound(raw_rule));
        }
        self.replace_permission_rules(directory.as_deref(), &current)
            .await?;
        Ok(())
    }

    /// 查询各配置来源里的规则；没有规则的来源不返回。
    pub async fn load_permission_rules(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<PermissionRulesOfSource>, PermissionError> {
        let sources = [
            PermissionRuleSource::UserSettings,
            PermissionRuleSource::AdditionalSettings,
            PermissionRuleSource::ProjectSettings,
            PermissionRuleSource::LocalSettings,
            PermissionRuleSource::FlagSettings,
        ];
        let mut result = Vec::new();
        for source in sources {
            let rules = self.read_permission_rules(directory, source).await?;
            if !(rules.allow.is_empty() && rules.deny.is_empty() && rules.ask.is_empty()) {
                result.push(rules);
            }
        }
        Ok(result)
    }
}

impl PermissionSettingsWriter for SettingsPermissionRuleWriter {
    fn write_permission_rules<'a>(
        &'a self,
        source: &'a str,
        directory: Option<&'a str>,
        rules: Vec<RuleSpec>,
    ) -> permission_approval_contracts::permission_approval::ApprovalFuture<'a, ()> {
        Box::pin(async move {
            let source = rule_source_by_name(source).ok_or_else(|| {
                ApprovalError::InvalidRequest(format!("unknown rule source: {source}"))
            })?;
            if !is_editable_rule_source(source) {
                return Err(ApprovalError::InvalidRequest(format!(
                    "rule source {source:?} is read-only"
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
