//! 插件管理在设置文件里读写的字段。
//!
//! 插件的启用状态记录在设置文件的 `enabledPlugins` 里：用户级的在用户目录的
//! `settings.json`，项目级的在项目目录的 `.cac/settings.json`，项目本地的在
//! 项目目录的 `.cac/settings.local.json`。市场的白名单和黑名单读取用户级设置。
//! 读写都经过配置插件发布的服务，这样文件的格式、加锁和变更通知都由它负责。
//! 配置插件只返回登记过的字段，所以这三个字段都要在这里登记。

use crate::policy::MarketplacePolicy;
use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, Document, FieldSpec, LayerStatus, Registration,
    SettingsEdit, SettingsError, SettingsValue, WorkspaceBinding, WritableSource, WriteFields,
};
use plugin_management_contracts::{PluginError, PluginScope};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// 登记字段的所属方。写入时沿用同一个名称。
const OWNER: &str = "plugin_management";
/// 记录插件启用状态的字段。
const ENABLED_PLUGINS: &str = "enabledPlugins";

/// `enabledPlugins` 里一个插件的取值。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EnabledValue {
    /// 明确的启用或者禁用。
    Flag(bool),
    /// 版本的约束。写出它的插件视为启用。
    Versions(Vec<String>),
}

impl EnabledValue {
    /// 这个取值是否表示启用。
    pub fn is_enabled(&self) -> bool {
        match self {
            Self::Flag(flag) => *flag,
            Self::Versions(_) => true,
        }
    }
}

/// 一个项目目录下三层设置里的 `enabledPlugins`，不含被更高层 null 遮住的记录。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EnabledLayers {
    /// 用户级设置里的记录。
    pub user: BTreeMap<String, EnabledValue>,
    /// 项目级设置里的记录。
    pub project: BTreeMap<String, EnabledValue>,
    /// 项目本地设置里的记录。
    pub local: BTreeMap<String, EnabledValue>,
}

impl EnabledLayers {
    /// 三层设置里对 `id` 最具体的一条记录；都没有时是 `None`。
    pub fn recorded(&self, id: &str) -> Option<&EnabledValue> {
        self.local
            .get(id)
            .or_else(|| self.project.get(id))
            .or_else(|| self.user.get(id))
    }

    /// 一个已安装的插件是否启用。项目本地优先于项目级，项目级优先于用户级；
    /// 三层都没有记录时视为启用。
    pub fn is_enabled(&self, id: &str) -> bool {
        self.recorded(id).is_none_or(EnabledValue::is_enabled)
    }

    /// 一个默认禁用的插件（例如内置插件）是否启用：只有明确的记录才算启用。
    pub fn is_enabled_unless_default_off(&self, id: &str) -> bool {
        self.recorded(id).is_some_and(EnabledValue::is_enabled)
    }

    /// 配置插件没有挂载时使用：没有任何记录，所有插件都按启用处理。
    pub fn assume_enabled() -> Self {
        Self::default()
    }
}

/// 工作区的层按优先级从低到高排列。null 遮住低层的记录，缺少字段则继承。
fn parse_enabled(layers: &[ConfigLayer]) -> EnabledLayers {
    let mut result = EnabledLayers::default();
    for layer in layers {
        if !matches!(layer.status, LayerStatus::Included)
            || !matches!(
                layer.source,
                ConfigSource::User | ConfigSource::Project | ConfigSource::Local
            )
        {
            continue;
        }
        let Some(field) = layer
            .values
            .as_ref()
            .and_then(|values| values.get(ENABLED_PLUGINS))
        else {
            continue;
        };
        if field.is_null() {
            result = EnabledLayers::default();
            continue;
        }
        let Some(entries) = field.as_object() else {
            continue;
        };
        for (id, value) in entries {
            let parsed = match value {
                SettingsValue::Null => {
                    result.user.remove(id);
                    result.project.remove(id);
                    continue;
                }
                SettingsValue::Bool(flag) => EnabledValue::Flag(*flag),
                SettingsValue::Array(versions) => EnabledValue::Versions(
                    versions
                        .iter()
                        .filter_map(|version| version.as_str().map(str::to_owned))
                        .collect(),
                ),
                _ => continue,
            };
            let records = match layer.source {
                ConfigSource::User => &mut result.user,
                ConfigSource::Project => &mut result.project,
                ConfigSource::Local => &mut result.local,
                _ => continue,
            };
            records.insert(id.clone(), parsed);
        }
    }
    result
}

fn settings_error(error: SettingsError) -> PluginError {
    PluginError::Unavailable(format!("settings cannot be accessed: {error}"))
}

fn enabled_edit(
    field: Option<&SettingsValue>,
    lower: &[ConfigLayer],
    id: &str,
    enabled: Option<bool>,
) -> Result<Option<SettingsEdit>, PluginError> {
    let mut entries = match field {
        None => Document::new(),
        Some(SettingsValue::Object(entries)) => entries.clone(),
        Some(SettingsValue::Null) if enabled.is_none() => return Ok(None),
        Some(SettingsValue::Null) => {
            // 整字段的 null 无法与单个开关共存，改用逐项 null 继续遮住低层已有的记录。
            let inherited = parse_enabled(lower);
            inherited
                .user
                .into_keys()
                .chain(inherited.project.into_keys())
                .map(|key| (key, SettingsValue::Null))
                .collect()
        }
        Some(_) => {
            return Err(PluginError::Unavailable(format!(
                "{ENABLED_PLUGINS} in the settings is not an object"
            )));
        }
    };
    if let Some(flag) = enabled {
        entries.insert(id.to_owned(), SettingsValue::Bool(flag));
    } else if entries.remove(id).is_none_or(|value| value.is_null()) {
        // 卸载只删除实际记录，保留显式的遮罩。
        return Ok(None);
    }
    let path = ENABLED_PLUGINS.to_owned();
    Ok(Some(if entries.is_empty() {
        SettingsEdit::Remove { path }
    } else {
        SettingsEdit::Set {
            path,
            value: SettingsValue::Object(entries),
        }
    }))
}

fn writable_source(scope: PluginScope) -> Result<WritableSource, PluginError> {
    match scope {
        PluginScope::User => Ok(WritableSource::User),
        PluginScope::Project => Ok(WritableSource::Project),
        PluginScope::Local => Ok(WritableSource::Local),
        PluginScope::Managed => Err(PluginError::Invalid(
            "scope".to_owned(),
            "builtin plugins are enabled at the user level".to_owned(),
        )),
    }
}

/// 经由配置服务读写插件管理使用的设置字段。
#[derive(Clone)]
pub struct SettingsAccess {
    provider: Arc<SettingsProvider>,
    writer: Arc<SettingsWriter>,
}

impl SettingsAccess {
    /// 用配置插件发布的读写服务创建。
    pub fn new(provider: Arc<SettingsProvider>, writer: Arc<SettingsWriter>) -> Self {
        Self { provider, writer }
    }

    /// 向配置注册表登记 `enabledPlugins` 和市场的白名单、黑名单。登记是幂等的，
    /// 插件重新激活时可以再次调用。
    ///
    /// # Errors
    ///
    /// 字段路径与其他所有者冲突，或者注册表不可用时返回错误。
    pub fn register(registry: &ConfigSchemaRegistry) -> Result<(), SettingsError> {
        registry.register_fields(Registration::new(
            OWNER,
            [
                FieldSpec::object(ENABLED_PLUGINS).open().writable_in([
                    WritableSource::User,
                    WritableSource::Project,
                    WritableSource::Local,
                ]),
                // 两个列表只认用户级的设置：项目里的设置不能放宽或收紧它们。
                FieldSpec::array(crate::policy::STRICT_FIELD).only_in([WritableSource::User]),
                FieldSpec::array(crate::policy::BLOCKED_FIELD).only_in([WritableSource::User]),
            ],
        ))
    }

    /// 打开 `directory` 这个项目目录的设置。请求给出的目录就是项目目录：不在
    /// 它的基础上向上查找。
    async fn bind(&self, directory: &Path) -> Result<BoundWorkspace, PluginError> {
        self.provider
            .bind_workspace(WorkspaceBinding {
                root: directory.to_path_buf(),
                directory: directory.to_path_buf(),
                enabled_sources: None,
                flag_document: None,
            })
            .await
            .map_err(settings_error)
    }

    /// 读取 `directory` 这个项目目录下三层设置里的插件启用状态。
    ///
    /// # Errors
    ///
    /// 配置插件无法读取设置，或者目录不存在时返回错误。
    pub async fn enabled(&self, directory: &Path) -> Result<EnabledLayers, PluginError> {
        let workspace = self.bind(directory).await?;
        Ok(parse_enabled(&self.layers(&workspace).await?))
    }

    async fn layers(&self, workspace: &BoundWorkspace) -> Result<Vec<ConfigLayer>, PluginError> {
        let read = self
            .provider
            .read_config(workspace, None)
            .await
            .map_err(settings_error)?;
        let ConfigRead::Workspace(view) = read else {
            return Err(PluginError::Unavailable(
                "the configuration service did not return a workspace view".to_owned(),
            ));
        };
        Ok(view.layers)
    }

    /// 读取用户级设置里市场的白名单和黑名单。
    ///
    /// # Errors
    ///
    /// 配置插件无法读取设置，或者目录不存在时返回错误。
    pub async fn policy(&self, directory: &Path) -> Result<MarketplacePolicy, PluginError> {
        let workspace = self.bind(directory).await?;
        let read = self
            .provider
            .read_config(&workspace, Some(ConfigSource::User))
            .await
            .map_err(settings_error)?;
        let ConfigRead::Layer(view) = read else {
            return Err(PluginError::Unavailable(
                "the user settings layer cannot be read".to_owned(),
            ));
        };
        // 只有确实缺少用户配置时才使用缺省策略。任一用户文件损坏都可能使
        // 整层不可读，此时把缺失的 values 当作空配置会解除市场限制。
        let values = match (view.layer.status, view.layer.values.as_ref()) {
            (LayerStatus::Missing, _) => return Ok(MarketplacePolicy::default()),
            (LayerStatus::Included, Some(values)) => values,
            _ => {
                return Err(PluginError::Unavailable(
                    "the user settings layer cannot be read for marketplace policy".to_owned(),
                ));
            }
        };
        // 单字段校验失败不会使整层失效，只检查与市场策略有关的诊断。
        if view.diagnostics.iter().any(|issue| {
            matches!(
                issue.path.as_str(),
                crate::policy::STRICT_FIELD | crate::policy::BLOCKED_FIELD
            )
        }) {
            return Err(PluginError::Unavailable(
                "the user marketplace policy is invalid".to_owned(),
            ));
        }
        let document = serde_json::to_value(values).map_err(|error| {
            PluginError::Unavailable(format!("settings cannot be read: {error}"))
        })?;
        Ok(MarketplacePolicy::from_settings(&document))
    }

    /// 在 `scope` 对应的设置文件里记录插件 `id` 的启用状态；`enabled` 为 `None`
    /// 时删除这条记录。
    ///
    /// # Errors
    ///
    /// 配置插件无法写入，或者文件在读取之后被改动时返回错误。
    pub async fn set_enabled(
        &self,
        scope: PluginScope,
        directory: &Path,
        id: &str,
        enabled: Option<bool>,
    ) -> Result<(), PluginError> {
        let source = writable_source(scope)?;
        let workspace = self.bind(directory).await?;
        let layers = self.layers(&workspace).await?;
        let Some(index) = layers
            .iter()
            .position(|layer| layer.source == source.into())
        else {
            return Err(PluginError::Unavailable(
                "the settings layer cannot be written".to_owned(),
            ));
        };
        let layer = &layers[index];
        let hash = layer
            .hash
            .ok_or_else(|| PluginError::Unavailable("the settings layer has no hash".to_owned()))?;
        let field = layer
            .values
            .as_ref()
            .and_then(|values| values.get(ENABLED_PLUGINS));
        let Some(edit) = enabled_edit(field, &layers[..index], id, enabled)? else {
            return Ok(());
        };
        self.writer
            .for_owner(OWNER)
            .write_fields(&workspace, WriteFields::edits(source, hash, vec![edit]))
            .await
            .map_err(settings_error)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/settings/tests.rs"]
mod tests;
