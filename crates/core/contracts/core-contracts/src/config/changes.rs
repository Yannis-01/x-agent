//! 配置路径变化、摘要和代码声明的更新方式。

use super::{ConfigError, PluginCatalog, Profile};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum UpdatePolicy {
    HotUpdate,
    FiberUpdate,
    EraReplace,
}

#[derive(Debug, Eq, PartialEq)]
pub struct FieldChange {
    pub path: String,
    pub policy: UpdatePolicy,
    pub old_digest: String,
    pub new_digest: String,
}

#[doc(hidden)]
pub fn changes(
    old: &Profile,
    new: &Profile,
    catalog: &PluginCatalog,
) -> Result<Vec<FieldChange>, ConfigError> {
    let old = serde_json::to_value(old).map_err(ConfigError::encode)?;
    let new = serde_json::to_value(new).map_err(ConfigError::encode)?;
    let mut changed = Vec::new();
    compare("", &old, &new, catalog, &mut changed)?;
    Ok(changed)
}

fn compare(
    path: &str,
    old: &Value,
    new: &Value,
    catalog: &PluginCatalog,
    changed: &mut Vec<FieldChange>,
) -> Result<(), ConfigError> {
    if old == new {
        return Ok(());
    }
    let field_policy = if path == "feature_flags" {
        Some(UpdatePolicy::HotUpdate)
    } else {
        plugin_setting_policy(path, catalog)
    };
    if field_policy.is_none()
        && let (Value::Object(old), Value::Object(new)) = (old, new)
    {
        for key in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
            let child = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            compare(
                &child,
                old.get(key).unwrap_or(&Value::Null),
                new.get(key).unwrap_or(&Value::Null),
                catalog,
                changed,
            )?;
        }
    } else {
        changed.push(FieldChange {
            path: path.into(),
            policy: field_policy.unwrap_or_else(|| required_policy(path)),
            old_digest: hash(&serde_json::to_vec(old).map_err(ConfigError::encode)?),
            new_digest: hash(&serde_json::to_vec(new).map_err(ConfigError::encode)?),
        });
    }
    Ok(())
}

fn plugin_setting_policy(path: &str, catalog: &PluginCatalog) -> Option<UpdatePolicy> {
    let rest = path.strip_prefix("plugins.")?;
    let (slot, field) = rest.split_once(".config.")?;
    Some(catalog.get(slot)?.fields.get(field)?.update)
}

fn required_policy(path: &str) -> UpdatePolicy {
    match path {
        // 仅显式声明的参数支持原地变更，未分类字段默认需要新运行身份。
        "rate_limit.token_bucket_capacity"
        | "rate_limit.token_bucket_refill_per_second"
        | "runtime.plugin_health.window_seconds"
        | "runtime.plugin_health.error_rate_percent"
        | "runtime.plugin_health.p95_baseline_multiplier"
        | "runtime.plugin_health.cooldown_seconds" => UpdatePolicy::HotUpdate,
        "runtime.maintenance_drain_timeout_seconds"
        | "storage.sqlite_read_connections"
        | "storage.snapshot_fact_threshold"
        | "storage.snapshot_size_threshold_bytes"
        | "session.queue_limit"
        | "session.retention_days"
        | "backup.local_time"
        | "backup.retention_days" => UpdatePolicy::FiberUpdate,
        _ => UpdatePolicy::EraReplace,
    }
}

#[doc(hidden)]
pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
