//! 插件版本路由、生命周期和 Turn 版本固定。

use super::*;
use semver::Version;
use std::collections::BTreeMap;
use std::sync::Arc;

mod candidate;
mod composition;
mod disconnect;
mod upgrade;

/// 应用层路由状态。它与插件进程生命周期分开记录，避免撤销和排空
/// 被错误地当成进程停止。
#[derive(Clone, Debug)]
struct RouteRecord {
    manifest: PluginManifest,
    lifecycle: LifecycleController,
    state: RouteState,
    load_entry: Option<PluginLoad>,
    instance: Option<Arc<()>>,
    package_sha256: Option<String>,
}

/// 管理动态插件的当前路由，并为每个 Turn 固定插件软件版本。
#[derive(Clone, Debug, Default)]
pub struct PluginRouter {
    routes: BTreeMap<(String, String), RouteRecord>,
    current: BTreeMap<String, String>,
    previous: BTreeMap<String, String>,
    turn_pins: BTreeMap<String, BTreeMap<String, String>>,
    builtin_services: BTreeMap<String, Version>,
    host: HostCompatibility,
}

pub use plugin_framework_contracts::plugin_management::{CandidateAttempt, RouteError, RouteState};

impl PluginRouter {
    pub fn with_host_compatibility(host: HostCompatibility) -> Self {
        Self {
            host,
            ..Self::default()
        }
    }

    /// 注册已完成签名校验的插件版本，初始进入 Candidate 路由状态。
    pub fn register(&mut self, verified: VerifiedPlugin) -> Result<(), RouteError> {
        self.register_plugin(verified, None)
    }

    /// 登记通过完整 ZIP 验证的包，并绑定后续启动必须使用的包摘要。
    pub fn register_verified_package(
        &mut self,
        package: &dyn plugin_framework_contracts::plugin_management::PackageView,
    ) -> Result<(), RouteError> {
        let package = verified_package(package)?;
        self.register_plugin(
            package.plugin().clone(),
            Some(package.package_sha256().to_owned()),
        )
    }

    /// 原样重试时使用现有登记。相同插件版本的其他包仍按版本冲突处理。
    pub fn bind_verified_package(
        &mut self,
        package: &dyn plugin_framework_contracts::plugin_management::PackageView,
    ) -> Result<(), RouteError> {
        let package = verified_package(package)?;
        let manifest = &package.plugin().manifest;
        match self.record(&manifest.plugin_id, &manifest.plugin_version) {
            Ok(record) if record.package_sha256.as_deref() == Some(package.package_sha256()) => {
                Ok(())
            }
            Ok(_) => Err(RouteError::Duplicate),
            Err(RouteError::NotFound) => self.register_verified_package(package),
            Err(error) => Err(error),
        }
    }

    fn register_plugin(
        &mut self,
        verified: VerifiedPlugin,
        package_sha256: Option<String>,
    ) -> Result<(), RouteError> {
        verified.manifest.validate()?;
        self.host.check(&verified.manifest)?;
        let key = (
            verified.manifest.plugin_id.clone(),
            verified.manifest.plugin_version.clone(),
        );
        if self.routes.contains_key(&key) {
            return Err(RouteError::Duplicate);
        }
        self.routes.insert(
            key,
            RouteRecord {
                manifest: verified.manifest,
                lifecycle: LifecycleController::new(),
                state: RouteState::Candidate,
                load_entry: None,
                instance: None,
                package_sha256,
            },
        );
        Ok(())
    }

    /// 在同步装配中标记候选开始启动。跨异步边界的启动使用 `start_candidate`。
    pub fn start(&mut self, plugin_id: &str, version: &str) -> Result<(), RouteError> {
        let (plugin, plan) = self.plan_single_start(plugin_id, version)?;
        self.start_validated(&plan, &plugin, None)
    }

    /// 确认同步装配的候选可切流。
    pub fn confirm_ready(&mut self, plugin_id: &str, version: &str) -> Result<(), RouteError> {
        self.complete_start(plugin_id, version, None, LifecycleState::Active)
    }

    /// 记录同步装配的候选启动失败，以便应用层清理后重试。
    pub fn fail_start(&mut self, plugin_id: &str, version: &str) -> Result<(), RouteError> {
        self.complete_start(plugin_id, version, None, LifecycleState::Failed)
    }

    /// 停止新 Turn 路由到指定版本，已固定该版本的 Turn 不受影响。
    pub fn revoke(&mut self, plugin_id: &str, version: &str) -> Result<(), RouteError> {
        let record = self.record_mut(plugin_id, version)?;
        if record.state == RouteState::Revoked {
            return Ok(());
        }
        // 撤销先切断新请求。活动版本进入排空，保留已有 Turn 的运行机会。
        let next = match record.lifecycle.state() {
            LifecycleState::Active if record.state == RouteState::Routed => {
                Some(LifecycleState::Draining)
            }
            LifecycleState::Draining => None,
            _ => Some(LifecycleState::Revoked),
        };
        if let Some(next) = next {
            record
                .lifecycle
                .transition(next)
                .map_err(|_| RouteError::InvalidState)?;
        }
        record.state = RouteState::Revoked;
        record.instance = None;
        if self
            .current
            .get(plugin_id)
            .is_some_and(|current| current == version)
        {
            self.current.remove(plugin_id);
        }
        if self
            .previous
            .get(plugin_id)
            .is_some_and(|previous| previous == version)
            || !self.current.contains_key(plugin_id)
        {
            self.previous.remove(plugin_id);
        }
        Ok(())
    }

    /// 返回当前 Routed 版本，供新 Turn 建立固定版本集合。
    pub fn routed_version(&self, plugin_id: &str) -> Result<&str, RouteError> {
        let version = self
            .current
            .get(plugin_id)
            .ok_or(RouteError::NoRoutedVersion)?;
        let record = self
            .record(plugin_id, version)
            .map_err(|_| RouteError::NoRoutedVersion)?;
        if record.state != RouteState::Routed {
            return Err(RouteError::NoRoutedVersion);
        }
        Ok(version)
    }

    /// 固定一个 Turn 使用的插件版本集合，Invocation 期间不会随路由切换。
    pub fn pin_turn(
        &mut self,
        turn_id: &str,
        plugin_ids: &[&str],
    ) -> Result<BTreeMap<String, String>, RouteError> {
        if self.turn_pins.contains_key(turn_id) {
            return Err(RouteError::TurnAlreadyPinned);
        }
        let mut pins = BTreeMap::new();
        for plugin_id in plugin_ids {
            let mut remaining = vec![PluginIdentity::new(
                *plugin_id,
                self.routed_version(plugin_id)?,
            )];
            while let Some(plugin) = remaining.pop() {
                if pins.contains_key(&plugin.plugin_id) {
                    continue;
                }
                let entry = self.load_entry(&plugin.plugin_id, &plugin.version)?;
                for binding in &entry.bindings {
                    if let ServiceSource::Plugin(provider) = &binding.source {
                        if self.routed_version(&provider.plugin_id).ok()
                            != Some(provider.version.as_str())
                        {
                            return Err(RouteError::DependencyNotReady(binding.name.clone()));
                        }
                        remaining.push(provider.clone());
                    }
                }
                pins.insert(plugin.plugin_id, plugin.version);
            }
        }
        self.turn_pins.insert(turn_id.to_owned(), pins.clone());
        Ok(pins)
    }

    /// 查询 Turn 固定的插件版本集合。
    pub fn turn_pins(&self, turn_id: &str) -> Option<&BTreeMap<String, String>> {
        self.turn_pins.get(turn_id)
    }

    /// Turn 完成或取消后释放版本固定记录。
    pub fn release_turn(&mut self, turn_id: &str) -> bool {
        self.turn_pins.remove(turn_id).is_some()
    }

    /// 返回插件 Manifest，供 Capability Gateway 做权限和能力判断。
    pub fn manifest(&self, plugin_id: &str, version: &str) -> Result<&PluginManifest, RouteError> {
        self.record(plugin_id, version)
            .map(|record| &record.manifest)
    }

    fn record(&self, plugin_id: &str, version: &str) -> Result<&RouteRecord, RouteError> {
        self.routes
            .get(&(plugin_id.to_owned(), version.to_owned()))
            .ok_or(RouteError::NotFound)
    }

    fn record_mut(
        &mut self,
        plugin_id: &str,
        version: &str,
    ) -> Result<&mut RouteRecord, RouteError> {
        self.routes
            .get_mut(&(plugin_id.to_owned(), version.to_owned()))
            .ok_or(RouteError::NotFound)
    }
}

trait CandidateAttemptExt {
    fn matches(&self, record: &RouteRecord) -> bool;
}
impl CandidateAttemptExt for CandidateAttempt {
    fn matches(&self, record: &RouteRecord) -> bool {
        record
            .instance
            .as_ref()
            .is_some_and(|identity| Arc::ptr_eq(self.identity(), identity))
    }
}

impl plugin_framework_contracts::plugin_management::PluginRouting for PluginRouter {
    fn preflight_candidate_start(&self, id: &str, version: &str) -> Result<(), RouteError> {
        PluginRouter::preflight_candidate_start(self, id, version)
    }
    fn bind_verified_package(
        &mut self,
        p: &dyn plugin_framework_contracts::plugin_management::PackageView,
    ) -> Result<(), RouteError> {
        PluginRouter::bind_verified_package(self, p)
    }
    fn manifest(&self, id: &str, version: &str) -> Result<&PluginManifest, RouteError> {
        PluginRouter::manifest(self, id, version)
    }
    fn start_candidate(&mut self, id: &str, version: &str) -> Result<CandidateAttempt, RouteError> {
        PluginRouter::start_candidate(self, id, version)
    }
    fn start_candidate_from_plan(
        &mut self,
        p: &LoadPlan,
        id: &PluginIdentity,
    ) -> Result<CandidateAttempt, RouteError> {
        PluginRouter::start_candidate_from_plan(self, p, id)
    }
    fn confirm_candidate_ready(&mut self, a: &CandidateAttempt) -> Result<(), RouteError> {
        PluginRouter::confirm_candidate_ready(self, a)
    }
    fn fail_candidate(&mut self, a: &CandidateAttempt) -> Result<(), RouteError> {
        PluginRouter::fail_candidate(self, a)
    }
    fn promote(&mut self, id: &str, version: &str) -> Result<(), RouteError> {
        PluginRouter::promote(self, id, version)
    }
    fn promote_plan(&mut self, p: &LoadPlan) -> Result<(), RouteError> {
        PluginRouter::promote_plan(self, p)
    }
    fn withdraw_running_attempt(&mut self, a: &CandidateAttempt) -> Result<(), RouteError> {
        PluginRouter::withdraw_running_attempt(self, a)
    }
    fn rollback_running_attempts(
        &mut self,
        a: &[(&CandidateAttempt, &CandidateAttempt)],
    ) -> Result<Vec<PluginIdentity>, RouteError> {
        PluginRouter::rollback_running_attempts(self, a)
    }
}

// Any 的类型身份不能由 PackageView 实现者覆盖，所有字段均读取验证器拥有的对象。
fn verified_package(
    package: &dyn plugin_framework_contracts::plugin_management::PackageView,
) -> Result<&VerifiedPluginPackage, RouteError> {
    let package: &dyn std::any::Any = package;
    package
        .downcast_ref::<VerifiedPluginPackage>()
        .ok_or(RouteError::UnverifiedPackage)
}
