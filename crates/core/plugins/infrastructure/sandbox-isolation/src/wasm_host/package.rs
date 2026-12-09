//! 已验签的插件包到 Core Wasm 字节 ABI 的装配边界。

use crate::wasm_host::{
    HostError, ResourceKind, WasiHealthError, WasiRuntimeHealth, WasmBytePlugin, WasmHost,
    WasmLimits,
};
use agent_plugin_package::HostCompatibility;
use agent_runtime_health::RuntimeHealthPolicy;
use plugin_framework_contracts::plugin_management::{
    CapabilityDecl, PluginIdentity, ResourceLimits, RuntimeKind,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock, atomic::AtomicUsize},
    time::{Duration, Instant},
};

/// 从已验证工件创建、绑定到一个确切能力的 WASM 插件。
pub struct VerifiedWasmPlugin {
    identity: PluginIdentity,
    capability: CapabilityDecl,
    plugin: WasmBytePlugin,
}

impl VerifiedWasmPlugin {
    pub fn identity(&self) -> &PluginIdentity {
        &self.identity
    }

    pub fn capability(&self) -> &CapabilityDecl {
        &self.capability
    }

    pub fn invoke(&self, input: &[u8]) -> Result<Vec<u8>, HostError> {
        self.plugin.invoke(input)
    }

    /// 返回宿主记录的首个封存原因。读取状态不触发来宾执行。
    pub fn exhausted_resource(&self) -> Option<ResourceKind> {
        self.plugin.0.exhausted_resource()
    }
}

impl WasmHost {
    /// 使用管理器验签并绑定了摘要的内存工件，避免重新读取未经校验的文件。
    /// 调用方从已获授权的路由提供完整能力标识与当前宿主兼容性。
    pub fn load_verified_package(
        &self,
        package: &dyn plugin_framework_contracts::plugin_management::PackageView,
        compatibility: &HostCompatibility,
        capability: &CapabilityDecl,
    ) -> Result<VerifiedWasmPlugin, HostError> {
        let package = agent_plugin_package::VerifiedPluginPackage::from_view(package)
            .ok_or(HostError::UnverifiedPackage)?;
        let _generation = self.runtime.enter_generation()?;
        let manifest = &package.plugin().manifest;
        let (name, bytes) = package.artifact();
        if manifest.runtime_kind != RuntimeKind::Wasm || name != "plugin.wasm" {
            return Err(HostError::PackageRuntimeMismatch);
        }
        compatibility.check(manifest)?;
        if !manifest.capabilities.contains(capability) {
            return Err(HostError::PackageCapabilityMismatch);
        }

        let limits = restrict(self.limits(), &manifest.resources)?;
        let mut plugin = self.load_bytes_v1(bytes)?;
        let identity = PluginIdentity::new(&manifest.plugin_id, &manifest.plugin_version);
        let budget = self
            .package_budgets
            .get(&identity, package.package_sha256())?;
        plugin.0.restrict(limits, budget);
        Ok(VerifiedWasmPlugin {
            identity,
            capability: capability.clone(),
            plugin,
        })
    }
}

pub(super) fn restrict(
    host: WasmLimits,
    declared: &ResourceLimits,
) -> Result<WasmLimits, HostError> {
    let limits = WasmLimits {
        fuel: host.fuel.min(declared.fuel),
        max_memory_bytes: host
            .max_memory_bytes
            .min(usize::try_from(declared.memory_bytes).unwrap_or(usize::MAX)),
        max_concurrent_invocations: host
            .max_concurrent_invocations
            .min(usize::try_from(declared.concurrency).unwrap_or(usize::MAX)),
        invocation_timeout: host
            .invocation_timeout
            .min(Duration::from_secs(declared.deadline_seconds)),
        ..host
    };
    limits.validate()?;
    Ok(limits)
}

#[derive(Default)]
pub(super) struct PackageBudgets(Mutex<BudgetVersions>);

#[derive(Default)]
struct BudgetVersions {
    loaded: BTreeMap<PluginIdentity, Arc<PackageBudget>>,
    wasi_policy: Option<RuntimeHealthPolicy>,
}

pub(super) struct PackageBudget {
    package_sha256: String,
    pub(super) active: AtomicUsize,
    exhausted: OnceLock<ResourceKind>,
    wasi_health: OnceLock<WasiRuntimeHealth>,
}

impl PackageBudget {
    pub(super) fn exhausted_resource(&self) -> Option<ResourceKind> {
        self.exhausted.get().copied()
    }

    pub(super) fn seal(&self, resource: ResourceKind) {
        // 同一宿主中所有能力与句柄保留同一份首次实际超限证据。
        let _ = self.exhausted.set(resource);
    }

    pub(super) fn wasi_health(&self) -> Option<&WasiRuntimeHealth> {
        self.wasi_health.get()
    }
}

impl WasmHost {
    /// 装载前启用 WASI 健康监督。之后更新已监督的精确包及后续候选，保留观测历史。
    pub fn configure_wasi_health(
        &self,
        policy: RuntimeHealthPolicy,
        now: Instant,
    ) -> Result<(), WasiHealthError> {
        let mut versions = self
            .package_budgets
            .0
            .lock()
            .map_err(|_| WasiHealthError::Unavailable)?;
        if versions.wasi_policy == Some(policy) {
            return Ok(());
        }
        WasiRuntimeHealth::new(policy)?;
        for health in versions
            .loaded
            .values()
            .filter_map(|budget| budget.wasi_health.get())
        {
            health.reconfigure(policy, now)?;
        }
        versions.wasi_policy = Some(policy);
        Ok(())
    }
}

impl PackageBudgets {
    pub(super) fn get(
        &self,
        identity: &PluginIdentity,
        package_sha256: &str,
    ) -> Result<Arc<PackageBudget>, HostError> {
        self.get_with(identity, package_sha256, false)
    }

    pub(super) fn get_wasi(
        &self,
        identity: &PluginIdentity,
        package_sha256: &str,
    ) -> Result<Arc<PackageBudget>, HostError> {
        self.get_with(identity, package_sha256, true)
    }

    fn get_with(
        &self,
        identity: &PluginIdentity,
        package_sha256: &str,
        wasi: bool,
    ) -> Result<Arc<PackageBudget>, HostError> {
        let mut versions = self
            .0
            .lock()
            .map_err(|_| HostError::Engine("WASM package budget is unavailable".into()))?;
        // 宿主生命周期内固定完整包摘要。重载同一包与各能力调用共享并发额度。
        let policy = versions.wasi_policy;
        let budget = versions.loaded.entry(identity.clone()).or_insert_with(|| {
            Arc::new(PackageBudget {
                package_sha256: package_sha256.to_owned(),
                active: AtomicUsize::new(0),
                exhausted: OnceLock::new(),
                wasi_health: OnceLock::new(),
            })
        });
        if budget.package_sha256 != package_sha256 {
            return Err(HostError::PackageVersionConflict);
        }
        if wasi
            && let Some(policy) = policy
            && budget.wasi_health.get().is_none()
        {
            // 在版本表锁内初始化，两个能力同时装载也只获得一份健康窗口。
            let health = WasiRuntimeHealth::new(policy)
                .map_err(|error| HostError::Engine(error.to_string()))?;
            let _ = budget.wasi_health.set(health);
        }
        Ok(Arc::clone(budget))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/wasm_host/package.rs"]
mod tests;
