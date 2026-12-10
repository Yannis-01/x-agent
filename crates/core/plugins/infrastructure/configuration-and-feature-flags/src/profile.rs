//! Profile overlays, value checks and security policy enforcement.
use crate::{
    ConfigError, PlatformLoginMode, PlatformLoginProfile, PluginCatalog, Profile,
    ToolIsolationMode, profile_plugins::validate_plugins,
};
use serde::de::IntoDeserializer;
use serde_yaml::Value;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub trait ProfileExt: Sized {
    /// Apply a single YAML layer to the code defaults.
    fn from_yaml(origin: &str, yaml: &str) -> Result<Self, ConfigError>;
    /// Check a fully assembled startup Profile, including directly constructed Profiles.
    fn validate_startup(&self, origin: &str) -> Result<(), ConfigError>;
    fn overlay(
        &self,
        origin: &str,
        yaml: &str,
        catalog: &PluginCatalog,
    ) -> Result<Self, ConfigError>;
    fn validate(&self, origin: &str) -> Result<(), ConfigError>;
    fn ensure_stricter(&self, prior: &Self, origin: &str) -> Result<(), ConfigError>;
}

pub trait PlatformLoginProfileExt {
    fn ensure_stricter(&self, prior: &Self, origin: &str) -> Result<(), ConfigError>;
}

impl ProfileExt for Profile {
    fn from_yaml(origin: &str, yaml: &str) -> Result<Self, ConfigError> {
        Self::default().overlay(origin, yaml, &PluginCatalog::new())
    }

    fn validate_startup(&self, origin: &str) -> Result<(), ConfigError> {
        self.validate(origin)?;
        self.ensure_stricter(&Self::default(), origin)?;
        validate_plugins(&self.plugins, &PluginCatalog::new(), origin)
    }

    fn overlay(
        &self,
        origin: &str,
        yaml: &str,
        catalog: &PluginCatalog,
    ) -> Result<Self, ConfigError> {
        // 先按原始 YAML 严格解码，保留未知字段、重复键和类型错误的行列位置。
        serde_path_to_error::deserialize::<_, Self>(serde_yaml::Deserializer::from_str(yaml))
            .map_err(|error| {
                let field = error.path().to_string();
                yaml_error(origin, field, error.into_inner())
            })?;
        let patch: Value =
            serde_yaml::from_str(yaml).map_err(|error| yaml_error(origin, ".", error))?;
        if !patch.is_mapping() {
            return Err(ConfigError::invalid(origin, ".", "根节点必须是映射"));
        }
        let mut value = serde_yaml::to_value(self).map_err(ConfigError::encode)?;
        apply_patch(&mut value, patch);
        let profile: Self =
            serde_path_to_error::deserialize(value.into_deserializer()).map_err(|error| {
                let field = error.path().to_string();
                yaml_error(origin, field, error.into_inner())
            })?;
        profile.validate(origin)?;
        profile.ensure_stricter(self, origin)?;
        validate_plugins(&profile.plugins, catalog, origin)?;
        Ok(profile)
    }

    fn validate(&self, origin: &str) -> Result<(), ConfigError> {
        let invalid = |field, reason| ConfigError::invalid(origin, field, reason);
        if self
            .security
            .platform_login
            .expected_provider_id
            .as_ref()
            .is_some_and(|id| {
                id.is_empty()
                    || id.len() > 64
                    || !id.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'-' | b'_' | b'.')
                    })
            })
        {
            return Err(invalid(
                "security.platform_login.expected_provider_id",
                "invalid platform login provider identifier",
            ));
        }
        let ipv4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let ipv6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let bind = &self.transport.bind;
        if bind.is_empty()
            || bind.len() > 2
            || (bind.len() == 2 && bind[0] == bind[1])
            || bind.iter().any(|addr| *addr != ipv4 && *addr != ipv6)
        {
            return Err(invalid("transport.bind", "只允许不重复的 127.0.0.1 或 ::1"));
        }
        if self.transport.api_prefix != "/api/v1" {
            return Err(invalid("transport.api_prefix", "必须使用 /api/v1"));
        }
        let fs = &self.fs;
        if fs.cwd.as_ref().is_some_and(|path| !path.is_absolute()) {
            return Err(invalid("fs.cwd", "必须使用绝对路径"));
        }
        if !(1..isize::MAX as usize).contains(&fs.diff_basis_max_bytes) {
            return Err(invalid("fs.diff_basis_max_bytes", "差异正文上限无效"));
        }
        if !(1..isize::MAX as usize).contains(&fs.max_text_bytes) {
            return Err(invalid("fs.max_text_bytes", "文本读取上限无效"));
        }
        if !(1..=8).contains(&self.storage.sqlite_read_connections) {
            return Err(invalid(
                "storage.sqlite_read_connections",
                "必须在 1 到 8 之间",
            ));
        }
        if !(1..=8).contains(&self.session.queue_limit) {
            return Err(invalid("session.queue_limit", "必须在 1 到 8 之间"));
        }
        if !valid_local_time(&self.backup.local_time) {
            return Err(invalid(
                "backup.local_time",
                "必须是 00:00 至 23:59 的本地时间",
            ));
        }
        let sandbox = &self.sandbox;
        // binary 仅在 required 时必填：preferred 未提供 binary 视为“未使能”，
        // 装配层走本地 provider（与现状一致）；一旦提供，preferred/required 都走沙箱，
        // 沙箱启动失败即启动失败（fail-closed，不静默降级）。
        if sandbox.tool_isolation == ToolIsolationMode::Required {
            let Some(binary) = &sandbox.binary else {
                return Err(invalid(
                    "sandbox.binary",
                    "tool_isolation=required 必须显式给出沙箱守护进程的绝对路径",
                ));
            };
            if !binary.is_absolute() {
                return Err(invalid("sandbox.binary", "必须使用绝对路径"));
            }
        } else if let Some(binary) = &sandbox.binary
            && !binary.is_absolute()
        {
            return Err(invalid("sandbox.binary", "必须使用绝对路径"));
        }
        if !(1..=127).contains(&sandbox.max_in_flight) {
            return Err(invalid(
                "sandbox.max_in_flight",
                "必须在 1 到 127 之间（低于守护进程任务注册表上限）",
            ));
        }
        if sandbox.poll_timeout_ms > 1000 {
            return Err(invalid(
                "sandbox.poll_timeout_ms",
                "必须在 0 到 1000 毫秒之间",
            ));
        }
        if sandbox.shutdown_grace_seconds == 0 {
            return Err(invalid("sandbox.shutdown_grace_seconds", "必须大于 0"));
        }
        let health = &self.runtime.plugin_health;
        if !(1..=100).contains(&health.error_rate_percent) {
            return Err(invalid(
                "runtime.plugin_health.error_rate_percent",
                "必须在 1 到 100 之间",
            ));
        }
        let positive_settings = [
            (
                "runtime.turn_deadline_seconds",
                self.runtime.turn_deadline_seconds,
            ),
            (
                "runtime.provider_call_deadline_seconds",
                self.runtime.provider_call_deadline_seconds,
            ),
            (
                "runtime.tool_call_deadline_seconds",
                self.runtime.tool_call_deadline_seconds,
            ),
            (
                "runtime.health_probe_deadline_seconds",
                self.runtime.health_probe_deadline_seconds,
            ),
            (
                "runtime.maintenance_drain_timeout_seconds",
                self.runtime.maintenance_drain_timeout_seconds,
            ),
            (
                "runtime.plugin_health.window_seconds",
                health.window_seconds,
            ),
            (
                "runtime.plugin_health.p95_baseline_multiplier",
                u64::from(health.p95_baseline_multiplier),
            ),
            (
                "runtime.plugin_health.cooldown_seconds",
                health.cooldown_seconds,
            ),
            (
                "storage.snapshot_fact_threshold",
                self.storage.snapshot_fact_threshold,
            ),
            (
                "storage.snapshot_size_threshold_bytes",
                self.storage.snapshot_size_threshold_bytes,
            ),
            (
                "session.retention_days",
                u64::from(self.session.retention_days),
            ),
            (
                "rate_limit.token_bucket_capacity",
                u64::from(self.rate_limit.token_bucket_capacity),
            ),
            (
                "rate_limit.token_bucket_refill_per_second",
                u64::from(self.rate_limit.token_bucket_refill_per_second),
            ),
            (
                "backup.retention_days",
                u64::from(self.backup.retention_days),
            ),
        ];
        for (field, value) in positive_settings {
            if value == 0 {
                return Err(invalid(field, "必须大于 0"));
            }
        }
        // SQLite 的日期函数只能表示四位年份。以 10000-01-01T00:00:00Z 为排他边界。
        let end_of_sqlite_dates = UNIX_EPOCH + Duration::from_secs(253_402_300_800);
        let session_retention =
            Duration::from_secs(u64::from(self.session.retention_days) * 86_400);
        if SystemTime::now()
            .checked_add(session_retention)
            .is_none_or(|cutoff| cutoff >= end_of_sqlite_dates)
        {
            return Err(invalid(
                "session.retention_days",
                "从当前 UTC 时间计算的保留截止日期超出 SQLite 日期范围",
            ));
        }
        Ok(())
    }

    fn ensure_stricter(&self, prior: &Self, origin: &str) -> Result<(), ConfigError> {
        // 对比上一层的实际结果，防止后层恢复代码默认值时扩大已收紧的边界。
        let [platform_login_mode, platform_login_provider] = restrictions(
            &self.security.platform_login,
            &prior.security.platform_login,
        );
        let prohibited = [
            (
                "transport.bind",
                self.transport
                    .bind
                    .iter()
                    .any(|addr| !prior.transport.bind.contains(addr)),
            ),
            (
                "security.require_signed_plugins",
                prior.security.require_signed_plugins && !self.security.require_signed_plugins,
            ),
            (
                "security.enforce_policy",
                prior.security.enforce_policy && !self.security.enforce_policy,
            ),
            (
                "security.reject_outside_workspace_links",
                prior.security.reject_outside_workspace_links
                    && !self.security.reject_outside_workspace_links,
            ),
            platform_login_mode,
            platform_login_provider,
            (
                "runtime.turn_deadline_seconds",
                self.runtime.turn_deadline_seconds > prior.runtime.turn_deadline_seconds,
            ),
            (
                "runtime.provider_call_deadline_seconds",
                self.runtime.provider_call_deadline_seconds
                    > prior.runtime.provider_call_deadline_seconds,
            ),
            (
                "runtime.tool_call_deadline_seconds",
                self.runtime.tool_call_deadline_seconds > prior.runtime.tool_call_deadline_seconds,
            ),
            (
                "runtime.health_probe_deadline_seconds",
                self.runtime.health_probe_deadline_seconds
                    > prior.runtime.health_probe_deadline_seconds,
            ),
            (
                "sandbox.tool_isolation",
                prior.sandbox.tool_isolation == ToolIsolationMode::Required
                    && self.sandbox.tool_isolation != ToolIsolationMode::Required,
            ),
        ];
        for (field, weakens_security) in prohibited {
            if weakens_security {
                return Err(ConfigError::weaker(origin, field));
            }
        }
        Ok(())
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

impl PlatformLoginProfileExt for PlatformLoginProfile {
    /// Check only the platform login security policy against the active Profile.
    fn ensure_stricter(&self, prior: &Self, origin: &str) -> Result<(), ConfigError> {
        for (field, weaker) in restrictions(self, prior) {
            if weaker {
                return Err(ConfigError::weaker(origin, field));
            }
        }
        Ok(())
    }
}

fn restrictions(
    candidate: &PlatformLoginProfile,
    prior: &PlatformLoginProfile,
) -> [(&'static str, bool); 2] {
    [
        (
            "security.platform_login.mode",
            prior.mode == PlatformLoginMode::Required
                && candidate.mode != PlatformLoginMode::Required,
        ),
        (
            "security.platform_login.expected_provider_id",
            prior.expected_provider_id.is_some()
                && candidate.expected_provider_id != prior.expected_provider_id,
        ),
    ]
}

fn valid_local_time(value: &str) -> bool {
    let [h1, h2, b':', m1, m2] = value.as_bytes() else {
        return false;
    };
    let Some((hour, minute)) = as_two_digits(*h1, *h2).zip(as_two_digits(*m1, *m2)) else {
        return false;
    };
    hour < 24 && minute < 60
}

fn as_two_digits(tens: u8, ones: u8) -> Option<u8> {
    (tens.is_ascii_digit() && ones.is_ascii_digit()).then(|| (tens - b'0') * 10 + (ones - b'0'))
}

fn yaml_error(origin: &str, field: impl Into<String>, error: serde_yaml::Error) -> ConfigError {
    let field = field.into();
    // 解码错误可能包含输入的原始值。插件字段只返回位置，不把误填的密钥带进日志。
    let detail = if field == "plugins" || field.starts_with("plugins.") {
        error
            .location()
            .map_or("插件配置格式无效".into(), |location| {
                format!(
                    "插件配置格式无效，行 {} 列 {}",
                    location.line(),
                    location.column()
                )
            })
    } else {
        error.to_string()
    };
    ConfigError::Yaml {
        origin: origin.into(),
        field,
        detail,
    }
}
