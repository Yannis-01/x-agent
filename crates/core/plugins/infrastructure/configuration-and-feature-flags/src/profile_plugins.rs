//! Validate Profile overrides against declared plugin slots.
use crate::{
    ConfigError, PluginCatalog, PluginProfile, PluginSchema, PluginSelectionPolicy, SettingKind,
    SettingValue, UpdatePolicy,
};
use std::collections::BTreeMap;

#[doc(hidden)]
pub(crate) fn initial_profiles(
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
                replace_policy: selection_policy(schema),
                config: BTreeMap::new(),
            },
        );
    }
    Ok(profiles)
}

#[doc(hidden)]
pub(crate) fn validate_plugins(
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
        if profile.replace_policy != selection_policy(schema) {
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

fn selection_policy(schema: &PluginSchema) -> PluginSelectionPolicy {
    if schema.replacements.is_empty() {
        PluginSelectionPolicy::Fixed
    } else {
        PluginSelectionPolicy::Allowlisted
    }
}
