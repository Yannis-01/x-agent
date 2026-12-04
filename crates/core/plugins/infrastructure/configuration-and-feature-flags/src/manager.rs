//! 可被 Session 和 Turn 固定引用的配置快照，以及原子切换和回滚。

use crate::{
    ConfigError, FieldChange, PlatformLoginProfile, PlatformLoginProfileExt, PluginCatalog,
    Profile, ProfileExt, Runtime, UpdatePolicy,
    profile_changes::{changes, hash},
    profile_plugins::{initial_profiles, validate_plugins},
};
use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

pub use configuration_and_feature_flags_contracts::config::{
    ConfigChange, ConfigSnapshot, ConfigSource, SCHEMA_VERSION,
};

/// Resolve an invocation's login policy using the committed Profile as its security baseline.
pub fn resolve_platform_login_policy(
    active: Option<Profile>,
    explicit_yaml: Option<&str>,
) -> Result<(PlatformLoginProfile, Duration), ConfigError> {
    let active = active.unwrap_or_default();
    let profile = match explicit_yaml {
        Some(yaml) => {
            // Inherit the committed deadline through YAML's leaf-wise overlay. Other
            // fields retain the existing standalone CLI Profile semantics.
            let baseline = Profile {
                runtime: Runtime {
                    health_probe_deadline_seconds: active.runtime.health_probe_deadline_seconds,
                    ..Runtime::default()
                },
                ..Profile::default()
            };
            let candidate =
                baseline.overlay("platform login profile", yaml, &PluginCatalog::new())?;
            candidate.security.platform_login.ensure_stricter(
                &active.security.platform_login,
                "platform login CLI profile",
            )?;
            candidate
        }
        None => active,
    };
    Ok((
        profile.security.platform_login,
        Duration::from_secs(profile.runtime.health_probe_deadline_seconds),
    ))
}

/// 已通过校验、尚未发布的快照。应用层可据此准备对应的运行时更新。
pub struct ConfigProposal {
    base: Arc<ConfigSnapshot>,
    snapshot: Arc<ConfigSnapshot>,
    fields: Vec<FieldChange>,
}

impl ConfigProposal {
    pub fn snapshot(&self) -> &ConfigSnapshot {
        &self.snapshot
    }

    pub fn fields(&self) -> &[FieldChange] {
        &self.fields
    }
}

pub struct ConfigManager {
    current: Arc<ConfigSnapshot>,
    previous: Option<Arc<ConfigSnapshot>>,
    catalog: PluginCatalog,
}

impl ConfigManager {
    pub fn new() -> Self {
        Self::with_profile(Profile::default(), PluginCatalog::new())
    }

    /// 只注册由宿主启用的插件实现，并用代码声明每个槽位的默认值。
    pub fn with_plugins(catalog: PluginCatalog) -> Result<Self, ConfigError> {
        let profile = Profile {
            plugins: initial_profiles(&catalog)?,
            ..Profile::default()
        };
        Ok(Self::with_profile(profile, catalog))
    }

    fn with_profile(profile: Profile, catalog: PluginCatalog) -> Self {
        Self {
            current: Arc::new(ConfigSnapshot {
                revision: 1,
                schema_version: SCHEMA_VERSION,
                created_at: SystemTime::now(),
                profile,
                sources: Vec::new(),
            }),
            previous: None,
            catalog,
        }
    }

    /// 固定当前快照，后续更新不改变已经获取的引用。
    pub fn current(&self) -> Arc<ConfigSnapshot> {
        Arc::clone(&self.current)
    }

    /// 从服务已核验的持久快照重新装配，只注册服务代码声明的默认槽位。
    pub fn restore(
        current: ConfigSnapshot,
        previous: Option<ConfigSnapshot>,
    ) -> Result<Self, ConfigError> {
        let catalog = PluginCatalog::new();
        for snapshot in std::iter::once(&current).chain(previous.as_ref()) {
            snapshot.profile.validate_startup("published profile")?;
            if snapshot.schema_version != SCHEMA_VERSION || snapshot.revision == 0 {
                return Err(ConfigError::SnapshotChanged);
            }
        }
        if (current.revision == 1) != previous.is_none()
            || previous
                .as_ref()
                .is_some_and(|previous| previous.revision.checked_add(1) != Some(current.revision))
        {
            return Err(ConfigError::SnapshotChanged);
        }
        Ok(Self {
            current: Arc::new(current),
            previous: previous.map(Arc::new),
            catalog,
        })
    }

    /// 由可信启动器替换其冻结配置，保留先前已持久接受的热策略值。
    pub fn startup_overlay(
        &self,
        mut startup: Profile,
        locked_fields: &[String],
    ) -> Result<(Profile, Vec<FieldChange>), ConfigError> {
        let previous = &self.current.profile;
        for field in locked_fields {
            match field.as_str() {
                "rate_limit.token_bucket_capacity" => {
                    startup.rate_limit.token_bucket_capacity =
                        previous.rate_limit.token_bucket_capacity
                }
                "rate_limit.token_bucket_refill_per_second" => {
                    startup.rate_limit.token_bucket_refill_per_second =
                        previous.rate_limit.token_bucket_refill_per_second
                }
                "runtime.plugin_health.window_seconds" => {
                    startup.runtime.plugin_health.window_seconds =
                        previous.runtime.plugin_health.window_seconds
                }
                "runtime.plugin_health.error_rate_percent" => {
                    startup.runtime.plugin_health.error_rate_percent =
                        previous.runtime.plugin_health.error_rate_percent
                }
                "runtime.plugin_health.p95_baseline_multiplier" => {
                    startup.runtime.plugin_health.p95_baseline_multiplier =
                        previous.runtime.plugin_health.p95_baseline_multiplier
                }
                "runtime.plugin_health.cooldown_seconds" => {
                    startup.runtime.plugin_health.cooldown_seconds =
                        previous.runtime.plugin_health.cooldown_seconds
                }
                _ => return Err(ConfigError::SnapshotChanged),
            }
        }
        startup.validate("startup profile overlay")?;
        startup.ensure_stricter(previous, "startup profile overlay")?;
        validate_plugins(&startup.plugins, &self.catalog, "startup profile overlay")?;
        let fields = changes(previous, &startup, &self.catalog)?;
        Ok((startup, fields))
    }

    /// 验证一层 YAML 后原子切换。调用方声明本次允许实施的最高更新等级。
    pub fn apply(
        &mut self,
        origin: &str,
        yaml: &str,
        allowed: UpdatePolicy,
    ) -> Result<ConfigChange, ConfigError> {
        let proposal = self.prepare_apply(origin, yaml, allowed)?;
        self.commit(proposal)
    }

    /// 在保留当前运行快照的情况下验证一层 YAML，并生成候选快照。
    pub fn prepare_apply(
        &self,
        origin: &str,
        yaml: &str,
        allowed: UpdatePolicy,
    ) -> Result<ConfigProposal, ConfigError> {
        let next = self.current.profile.overlay(origin, yaml, &self.catalog)?;
        let mut sources = self.current.sources.clone();
        sources.push(ConfigSource {
            path: origin.into(),
            sha256: hash(yaml.as_bytes()),
        });
        self.prepare(next, sources, allowed)
    }

    /// 回滚至上一份完整配置，保留历史快照并重新检查安全约束。
    pub fn rollback(&mut self, allowed: UpdatePolicy) -> Result<ConfigChange, ConfigError> {
        let proposal = self.prepare_rollback(allowed)?;
        self.commit(proposal)
    }

    /// 将上一份快照重新校验为候选，调用方可先完成所需运行时检查。
    pub fn prepare_rollback(&self, allowed: UpdatePolicy) -> Result<ConfigProposal, ConfigError> {
        let previous = self
            .previous
            .as_ref()
            .ok_or(ConfigError::NoPreviousSnapshot)?;
        previous.profile.validate("rollback")?;
        previous
            .profile
            .ensure_stricter(&self.current.profile, "rollback")?;
        validate_plugins(&previous.profile.plugins, &self.catalog, "rollback")?;
        self.prepare(previous.profile.clone(), previous.sources.clone(), allowed)
    }

    /// 只允许基于当前快照的候选发布，禁止落后的提案覆盖较新的配置。
    pub fn commit(&mut self, proposal: ConfigProposal) -> Result<ConfigChange, ConfigError> {
        if !Arc::ptr_eq(&self.current, &proposal.base) {
            return Err(ConfigError::SnapshotChanged);
        }
        if !proposal.fields.is_empty() {
            self.previous = Some(std::mem::replace(&mut self.current, proposal.snapshot));
        }
        Ok(ConfigChange {
            snapshot: self.current(),
            fields: proposal.fields,
        })
    }

    fn prepare(
        &self,
        profile: Profile,
        sources: Vec<ConfigSource>,
        allowed: UpdatePolicy,
    ) -> Result<ConfigProposal, ConfigError> {
        let fields = changes(&self.current.profile, &profile, &self.catalog)?;
        if let Some(field) = fields.iter().find(|field| field.policy > allowed) {
            return Err(ConfigError::UpdateRequires {
                path: field.path.clone(),
                required: field.policy,
                allowed,
            });
        }
        let snapshot = if fields.is_empty() {
            self.current()
        } else {
            let revision = self
                .current
                .revision
                .checked_add(1)
                .ok_or(ConfigError::RevisionExhausted)?;
            Arc::new(ConfigSnapshot {
                revision,
                schema_version: SCHEMA_VERSION,
                created_at: SystemTime::now(),
                profile,
                sources,
            })
        };
        Ok(ConfigProposal {
            base: self.current(),
            snapshot,
            fields,
        })
    }
}

impl Default for ConfigManager {
    fn default() -> Self {
        Self::new()
    }
}
