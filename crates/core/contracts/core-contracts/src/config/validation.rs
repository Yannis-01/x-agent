//! 配置值域与安全参数的单向覆盖规则。

use super::{ConfigError, Profile};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

impl Profile {
    #[doc(hidden)]
    pub fn validate(&self, origin: &str) -> Result<(), ConfigError> {
        let invalid = |field, reason| ConfigError::invalid(origin, field, reason);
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
        let fs = &self.core_primitives.fs;
        if fs.cwd.as_ref().is_some_and(|path| !path.is_absolute()) {
            return Err(invalid("core_primitives.fs.cwd", "必须使用绝对路径"));
        }
        for (field, size) in [
            ("core_primitives.fs.max_text_bytes", fs.max_text_bytes),
            (
                "core_primitives.fs.diff_basis_max_bytes",
                fs.diff_basis_max_bytes,
            ),
        ] {
            if !(1..isize::MAX as usize).contains(&size) {
                return Err(invalid(field, "文件大小上限无效"));
            }
        }
        if !(1..=65_536).contains(&fs.max_dir_entries) {
            return Err(invalid(
                "core_primitives.fs.max_dir_entries",
                "目录条目上限无效",
            ));
        }
        let observation = &fs.observation_policy;
        if !(16..=65_536).contains(&observation.max_observed_targets_per_session)
            || !(1..=4096).contains(&observation.max_sessions)
        {
            return Err(invalid(
                "core_primitives.fs.observation_policy",
                "观测容量无效",
            ));
        }
        let access = &self.security.file_access;
        if access
            .workspaces
            .keys()
            .any(|workspace| workspace.trim().is_empty())
            || std::iter::once(&access.default)
                .chain(access.workspaces.values())
                .any(|policy| {
                    policy
                        .writable_roots
                        .iter()
                        .chain(&policy.denied_write_roots)
                        .any(|root| !root.is_absolute())
                })
        {
            return Err(invalid(
                "security.file_access",
                "工作区标识必须非空，授权位置必须使用绝对路径",
            ));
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

    #[doc(hidden)]
    pub fn ensure_stricter(&self, prior: &Self, origin: &str) -> Result<(), ConfigError> {
        // 对比上一层的实际结果，防止后层恢复代码默认值时扩大已收紧的边界。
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
            (
                "security.file_access",
                self.security
                    .file_access
                    .widens(&prior.security.file_access),
            ),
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
        ];
        for (field, weakens_security) in prohibited {
            if weakens_security {
                return Err(ConfigError::weaker(origin, field));
            }
        }
        Ok(())
    }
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
