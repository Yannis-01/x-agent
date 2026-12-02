//! YAML Profile 结构与详细设计中的默认值。

use super::{
    ConfigError, FileSystemProfile, PluginCatalog, PluginProfile, plugins::validate_plugins,
};
use serde::{Deserialize, Serialize, de::IntoDeserializer};
use serde_yaml::Value;
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    pub transport: Transport,
    pub runtime: Runtime,
    pub storage: Storage,
    pub session: Session,
    pub rate_limit: RateLimit,
    pub backup: Backup,
    pub security: Security,
    // Preserve the serialized identity of existing Profiles with default FS settings.
    #[serde(skip_serializing_if = "FileSystemProfile::is_default")]
    pub fs: FileSystemProfile,
    pub plugins: BTreeMap<String, PluginProfile>,
}

impl Profile {
    /// 将单份 YAML 应用到代码默认值，拒绝未知字段和不安全覆盖。
    pub fn from_yaml(origin: &str, yaml: &str) -> Result<Self, ConfigError> {
        Self::default().overlay(origin, yaml, &PluginCatalog::new())
    }

    /// 核验服务装配收到的完整配置，覆盖非 YAML 调用方的创建路径。
    pub fn validate_startup(&self, origin: &str) -> Result<(), ConfigError> {
        self.validate(origin)?;
        self.ensure_stricter(&Self::default(), origin)?;
        validate_plugins(&self.plugins, &PluginCatalog::new(), origin)
    }

    #[doc(hidden)]
    pub fn overlay(
        &self,
        origin: &str,
        yaml: &str,
        catalog: &PluginCatalog,
    ) -> Result<Self, ConfigError> {
        // 先按原始 YAML 严格解码，保留未知字段、重复键和类型错误的行列位置。
        serde_path_to_error::deserialize::<_, Self>(serde_yaml::Deserializer::from_str(yaml))
            .map_err(|error| {
                let field = error.path().to_string();
                ConfigError::yaml(origin, field, error.into_inner())
            })?;
        let patch: Value =
            serde_yaml::from_str(yaml).map_err(|error| ConfigError::yaml(origin, ".", error))?;
        if !patch.is_mapping() {
            return Err(ConfigError::invalid(origin, ".", "根节点必须是映射"));
        }
        let mut value = serde_yaml::to_value(self).map_err(ConfigError::encode)?;
        apply_patch(&mut value, patch);
        let profile: Self =
            serde_path_to_error::deserialize(value.into_deserializer()).map_err(|error| {
                let field = error.path().to_string();
                ConfigError::yaml(origin, field, error.into_inner())
            })?;
        profile.validate(origin)?;
        profile.ensure_stricter(self, origin)?;
        validate_plugins(&profile.plugins, catalog, origin)?;
        Ok(profile)
    }
}

// 后一层只覆盖明确声明的叶子字段。列表视为一项完整设置，不能隐式追加。
fn apply_patch(current: &mut Value, patch: Value) {
    match (current, patch) {
        (Value::Mapping(current), Value::Mapping(patch)) => {
            for (key, value) in patch {
                match current.get_mut(&key) {
                    Some(existing) => apply_patch(existing, value),
                    None => {
                        current.insert(key, value);
                    }
                }
            }
        }
        (current, patch) => *current = patch,
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Transport {
    pub bind: Vec<IpAddr>,
    pub api_prefix: String,
    pub websocket: bool,
    pub sse: bool,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            bind: vec![
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(Ipv6Addr::LOCALHOST),
            ],
            api_prefix: "/api/v1".into(),
            websocket: true,
            sse: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Runtime {
    pub turn_deadline_seconds: u64,
    pub provider_call_deadline_seconds: u64,
    pub tool_call_deadline_seconds: u64,
    pub health_probe_deadline_seconds: u64,
    pub maintenance_drain_timeout_seconds: u64,
    pub memory_retrieval_enabled: bool,
    pub artifact_tool_enabled: bool,
    pub plugin_health: PluginHealth,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            turn_deadline_seconds: 1800,
            provider_call_deadline_seconds: 120,
            tool_call_deadline_seconds: 60,
            health_probe_deadline_seconds: 10,
            maintenance_drain_timeout_seconds: 60,
            memory_retrieval_enabled: false,
            artifact_tool_enabled: false,
            plugin_health: PluginHealth::default(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginHealth {
    pub window_seconds: u64,
    pub error_rate_percent: u8,
    pub p95_baseline_multiplier: u8,
    pub cooldown_seconds: u64,
}

impl Default for PluginHealth {
    fn default() -> Self {
        Self {
            window_seconds: 300,
            error_rate_percent: 5,
            p95_baseline_multiplier: 2,
            cooldown_seconds: 60,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub sqlite_read_connections: u8,
    pub snapshot_fact_threshold: u64,
    pub snapshot_size_threshold_bytes: u64,
}

impl Default for Storage {
    fn default() -> Self {
        Self {
            sqlite_read_connections: 8,
            snapshot_fact_threshold: 100,
            snapshot_size_threshold_bytes: 10_485_760,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Session {
    pub queue_limit: u8,
    pub retention_days: u32,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            queue_limit: 8,
            retention_days: 90,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RateLimit {
    pub token_bucket_capacity: u32,
    pub token_bucket_refill_per_second: u32,
}

impl Default for RateLimit {
    fn default() -> Self {
        Self {
            token_bucket_capacity: 20,
            token_bucket_refill_per_second: 5,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Backup {
    pub local_time: String,
    pub retention_days: u32,
}

impl Default for Backup {
    fn default() -> Self {
        Self {
            local_time: "03:00".into(),
            retention_days: 30,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Security {
    pub require_signed_plugins: bool,
    pub enforce_policy: bool,
    pub reject_outside_workspace_links: bool,
    /// Startup policy for the login provider selected by a trusted host.
    #[serde(skip_serializing_if = "PlatformLoginProfile::is_default")]
    pub platform_login: PlatformLoginProfile,
}

impl Default for Security {
    fn default() -> Self {
        Self {
            require_signed_plugins: true,
            enforce_policy: true,
            reject_outside_workspace_links: true,
            platform_login: PlatformLoginProfile::default(),
        }
    }
}

/// Whether a usable platform login provider is a prerequisite for startup.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformLoginMode {
    /// Start with an unavailable login capability when no provider is ready.
    #[default]
    Optional,
    /// Publish readiness only after the provider passes its probe.
    Required,
}

/// Policy received from the startup profile. Only the trusted host can supply an implementation.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlatformLoginProfile {
    /// Determines whether an unavailable provider blocks readiness.
    pub mode: PlatformLoginMode,
    /// Optionally pin the provider identifier declared by the bound instance.
    pub expected_provider_id: Option<String>,
}

impl PlatformLoginProfile {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}
