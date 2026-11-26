//! 由宿主代码声明的插件选择、字段类型和更新策略。

use super::{ConfigError, UpdatePolicy};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// 键是宿主声明的 Profile 槽位名称。YAML 无法新增槽位或修改其权限。
pub type PluginCatalog = BTreeMap<String, PluginSchema>;

#[derive(Clone, Debug)]
pub struct PluginSchema {
    pub implementation: String,
    pub replacements: BTreeSet<String>,
    pub enabled_by_default: bool,
    pub required: bool,
    pub fields: BTreeMap<String, PluginField>,
}

#[derive(Clone, Copy, Debug)]
pub struct PluginField {
    pub kind: SettingKind,
    pub update: UpdatePolicy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingKind {
    Boolean,
    PositiveInteger,
    Text,
    SecretReference,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginProfile {
    pub enabled: bool,
    pub implementation: String,
    pub replace_policy: PluginSelectionPolicy,
    pub config: BTreeMap<String, SettingValue>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginSelectionPolicy {
    #[default]
    Fixed,
    Allowlisted,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SecretReference {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SettingValue {
    Boolean(bool),
    Integer(u64),
    Text(String),
    SecretReference(SecretReference),
}

#[doc(hidden)]
pub fn initial_profiles(
    catalog: &PluginCatalog,
) -> Result<BTreeMap<String, PluginProfile>, ConfigError> {
    let mut profiles = BTreeMap::new();
    for (slot, schema) in catalog {
        let path = format!("plugins.{slot}");
        if !valid_path_segment(slot)
            || schema.implementation.trim().is_empty()
            || schema
                .replacements
                .iter()
                .any(|name| name.trim().is_empty())
            || (schema.required && !schema.enabled_by_default)
        {
            return Err(ConfigError::plugin("host", path, "宿主插件声明无效"));
        }
        for (name, field) in &schema.fields {
            if !valid_path_segment(name)
                || (field.kind == SettingKind::SecretReference
                    && field.update == UpdatePolicy::HotUpdate)
            {
                return Err(ConfigError::plugin(
                    "host",
                    format!("{path}.config.{name}"),
                    "字段名无效或凭据引用允许原地替换",
                ));
            }
        }
        profiles.insert(
            slot.clone(),
            PluginProfile {
                enabled: schema.enabled_by_default,
                implementation: schema.implementation.clone(),
                replace_policy: schema.selection_policy(),
                config: BTreeMap::new(),
            },
        );
    }
    Ok(profiles)
}

#[doc(hidden)]
pub fn validate_plugins(
    plugins: &BTreeMap<String, PluginProfile>,
    catalog: &PluginCatalog,
    origin: &str,
) -> Result<(), ConfigError> {
    for (slot, profile) in plugins {
        let path = format!("plugins.{slot}");
        let schema = catalog
            .get(slot)
            .ok_or_else(|| ConfigError::plugin(origin, path.clone(), "宿主未声明这个插件槽位"))?;
        if schema.required && !profile.enabled {
            return Err(ConfigError::plugin(origin, path, "配置不能停用必需插件"));
        }
        if profile.replace_policy != schema.selection_policy() {
            return Err(ConfigError::plugin(origin, path, "替换策略由宿主声明"));
        }
        if profile.implementation != schema.implementation
            && !schema.replacements.contains(&profile.implementation)
        {
            return Err(ConfigError::plugin(origin, path, "插件实现不在允许范围内"));
        }
        for (key, value) in &profile.config {
            let field_path = format!("{path}.config.{key}");
            let field = schema.fields.get(key).ok_or_else(|| {
                ConfigError::plugin(origin, field_path.clone(), "宿主未声明这个插件字段")
            })?;
            if !matches_kind(value, field.kind) {
                return Err(ConfigError::plugin(
                    origin,
                    field_path,
                    "设置类型或范围无效",
                ));
            }
        }
    }
    Ok(())
}

fn valid_path_segment(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn matches_kind(value: &SettingValue, kind: SettingKind) -> bool {
    match (value, kind) {
        (SettingValue::Boolean(_), SettingKind::Boolean)
        | (SettingValue::Text(_), SettingKind::Text) => true,
        (SettingValue::Integer(number), SettingKind::PositiveInteger) => *number > 0,
        (SettingValue::SecretReference(reference), SettingKind::SecretReference) => {
            !reference.name.trim().is_empty() && !reference.version.trim().is_empty()
        }
        _ => false,
    }
}

impl PluginSchema {
    fn selection_policy(&self) -> PluginSelectionPolicy {
        if self.replacements.is_empty() {
            PluginSelectionPolicy::Fixed
        } else {
            PluginSelectionPolicy::Allowlisted
        }
    }
}
