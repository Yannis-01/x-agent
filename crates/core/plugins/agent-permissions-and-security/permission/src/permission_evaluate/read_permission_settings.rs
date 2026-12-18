//! 用配置模块的 SettingsProvider 读取权限相关配置。
//! 工作目录决定读取哪个项目的配置：配置模块会把全局配置和该项目的配置合并后返回。
use crate::contracts::permission::{AdditionalDirectorySource, PermissionError, PermissionFuture};
use crate::contracts::permission_rules::PermissionRuleSource;
use crate::permission_evaluate::config::{
    AdditionalDirectoryLayer, PermissionSettings, ReadPermissionSettings,
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, WorkspaceBinding,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 配置里的一层规则：来源加上该层的允许、拒绝、询问规则。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PermissionRuleLayer {
    /// 规则来源，对应配置模块的配置分层。
    pub source: PermissionRuleSource,
    /// 允许规则。
    pub allow: Vec<String>,
    /// 拒绝规则。
    pub deny: Vec<String>,
    /// 询问规则。
    pub ask: Vec<String>,
}

/// 把配置分层对应到权限规则的来源。
fn rule_source(source: ConfigSource) -> PermissionRuleSource {
    match source {
        ConfigSource::User | ConfigSource::UserLocal => PermissionRuleSource::UserSettings,
        ConfigSource::Additional => PermissionRuleSource::AdditionalSettings,
        ConfigSource::Project => PermissionRuleSource::ProjectSettings,
        ConfigSource::Local => PermissionRuleSource::LocalSettings,
        ConfigSource::Flag | ConfigSource::Plugin => PermissionRuleSource::FlagSettings,
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn rules_of(permissions: Option<&Value>, key: &str) -> Vec<String> {
    strings(permissions.and_then(|p| p.get(key)))
}

/// TUI 等客户端在配置里把 bypass 模式写成 `bypass`，服务端的模式 ID 是 `bypassPermissions`；
/// 读取配置时把这个写法换成模式 ID，其余名称保持原样。
fn configured_default_mode(mode: &str) -> String {
    if mode.trim() == "bypass" {
        crate::permission_modes::BYPASS_PERMISSIONS_MODE_ID.to_owned()
    } else {
        mode.to_owned()
    }
}

/// 配置里的额外工作目录：只保留绝对路径的字符串，其余值不参与判断。
fn additional_directories(value: Option<&Value>) -> Vec<PathBuf> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str())
        .filter(|item| !item.trim().is_empty())
        .map(str::trim)
        .filter(|item| Path::new(item).is_absolute())
        .map(PathBuf::from)
        .collect()
}

/// 把配置分层对应到额外工作目录的来源。用户本地层没有对应的来源，归入其余配置来源。
fn directory_source(source: ConfigSource) -> AdditionalDirectorySource {
    match source {
        ConfigSource::User => AdditionalDirectorySource::UserSettings,
        ConfigSource::Project => AdditionalDirectorySource::ProjectSettings,
        ConfigSource::Local => AdditionalDirectorySource::LocalSettings,
        ConfigSource::UserLocal
        | ConfigSource::Additional
        | ConfigSource::Flag
        | ConfigSource::Plugin => AdditionalDirectorySource::OtherSettings,
    }
}

/// 从合并后的配置里取出权限模块需要的各项。
pub fn permission_settings_from_effective(effective: &Value) -> PermissionSettings {
    let permissions = effective.get("permissions");
    let explainer_enabled = effective
        .get("permissionExplainerEnabled")
        .and_then(Value::as_bool);
    let timeout = effective
        .get("permissionWaitTimeoutMs")
        .and_then(Value::as_i64)
        .filter(|ms| *ms > 0)
        .and_then(|ms| u64::try_from(ms).ok())
        .map(std::time::Duration::from_millis);
    PermissionSettings {
        default_mode: permissions
            .and_then(|p| p.get("defaultMode"))
            .and_then(Value::as_str)
            .map(configured_default_mode),
        allow_rules: rules_of(permissions, "allow"),
        deny_rules: rules_of(permissions, "deny"),
        ask_rules: rules_of(permissions, "ask"),
        additional_directories: additional_directories(
            permissions.and_then(|p| p.get("additionalDirectories")),
        ),
        permission_wait_timeout: timeout,
        disable_bypass_permissions: permissions
            .and_then(|p| p.get("disableBypassPermissionsMode"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        // 规格是默认开启：只有配置显式写 false 才关闭；缺省、null 或类型不符都按开启处理。
        explainer_enabled: explainer_enabled.unwrap_or(true),
        rule_layers: Vec::new(),
        additional_directory_layers: Vec::new(),
    }
}

/// 通过配置模块读取权限相关配置。
pub struct SettingsPermissionReader {
    provider: SettingsProvider,
}

impl SettingsPermissionReader {
    /// 使用配置模块发布的服务创建读取入口。
    pub fn new(provider: SettingsProvider) -> Self {
        Self { provider }
    }
}

impl ReadPermissionSettings for SettingsPermissionReader {
    fn read_permission_settings<'a>(
        &'a self,
        working_directory: Option<&'a Path>,
    ) -> PermissionFuture<'a, PermissionSettings> {
        Box::pin(async move {
            // 没有工作目录时使用当前进程目录，相当于只读取全局配置。
            let directory = working_directory
                .map(Path::to_path_buf)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_default();
            let workspace = self
                .provider
                .bind_workspace(WorkspaceBinding {
                    root: directory.clone(),
                    directory,
                    enabled_sources: None,
                    flag_document: None,
                })
                .await
                .map_err(|error| PermissionError::StoreFailure(error.to_string()))?;
            let read = self
                .provider
                .read_config(&workspace, None)
                .await
                .map_err(|error| PermissionError::StoreFailure(error.to_string()))?;
            let ConfigRead::Workspace(view) = read else {
                return Ok(PermissionSettings::default());
            };
            let Ok(effective) = serde_json::to_value(&view.effective) else {
                return Ok(PermissionSettings::default());
            };
            let mut settings = permission_settings_from_effective(&effective);
            // 按配置分层保留规则来源；内置规则不来自配置，这里不会出现。
            for layer in view.layers {
                let Some(values) = layer.values else {
                    continue;
                };
                let Ok(value) = serde_json::to_value(&values) else {
                    continue;
                };
                let permissions = value.get("permissions");
                let parsed = PermissionRuleLayer {
                    source: rule_source(layer.source),
                    allow: rules_of(permissions, "allow"),
                    deny: rules_of(permissions, "deny"),
                    ask: rules_of(permissions, "ask"),
                };
                if !(parsed.allow.is_empty() && parsed.deny.is_empty() && parsed.ask.is_empty()) {
                    settings.rule_layers.push(parsed);
                }
                let directories = additional_directories(
                    permissions.and_then(|p| p.get("additionalDirectories")),
                );
                if !directories.is_empty() {
                    settings
                        .additional_directory_layers
                        .push(AdditionalDirectoryLayer {
                            source: directory_source(layer.source),
                            directories,
                        });
                }
            }
            Ok(settings)
        })
    }
}

/// 让配置模块认识权限模块使用的配置项；没有登记的配置项不会出现在读取结果里。
/// `permissionExplainerEnabled` 默认开启，只有显式配置为 false 才关闭解释。
pub fn permission_field_registration()
-> configuration_and_feature_flags_contracts::settings::Registration {
    use configuration_and_feature_flags_contracts::settings::FieldSpec;
    configuration_and_feature_flags_contracts::settings::Registration::new(
        "permission",
        [
            FieldSpec::object("permissions").open(),
            FieldSpec::integer("permissionWaitTimeoutMs"),
            FieldSpec::boolean("permissionExplainerEnabled").default_value(true),
        ],
    )
}
