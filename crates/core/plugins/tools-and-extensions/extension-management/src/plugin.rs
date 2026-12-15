//! 动态插件管理的 Cordis 接口，沿用同一套包校验、安装和版本路由规则。

use crate::{
    HostCompatibility, HostCompatibilityError, InstallationError, PluginInstallationStore,
    PluginRouter, TrustedKeyRing, VerifiedPluginPackage, ZipPackageError, verify_zip_package,
};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use std::{convert::Infallible, io, path::Path, sync::Arc};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ManagedPluginError {
    #[error("plugin manager generation is unavailable")]
    Unavailable,
    #[error(transparent)]
    Verification(#[from] ZipPackageError),
    #[error(transparent)]
    Compatibility(#[from] HostCompatibilityError),
    #[error(transparent)]
    Installation(#[from] InstallationError),
}

/// 启动入口挂载可信管理器。每个应用路由范围拥有自己的现有路由状态机。
pub struct PluginManagerPlugin;

pub struct PluginManagerService {
    compatibility: HostCompatibility,
    cancellation: GenerationCancellation,
}

impl Service for PluginManagerService {
    const NAME: &'static str = "codeagent.plugin-manager";
}

impl PluginManagerService {
    pub fn is_available(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    /// 从应用的现有路由表固定候选。等待锁期间若代次结束，丢弃尚未发放的快照。
    pub fn select_route<T>(&self, select: impl FnOnce() -> T) -> Result<T, ManagedPluginError> {
        self.require_available()?;
        let selected = select();
        self.require_available()?;
        Ok(selected)
    }

    pub fn new_router(&self) -> Result<PluginRouter, ManagedPluginError> {
        self.require_available()?;
        Ok(PluginRouter::with_host_compatibility(
            self.compatibility.clone(),
        ))
    }

    pub fn open_installation(
        &self,
        root: impl AsRef<Path>,
    ) -> Result<PluginInstallationStore, ManagedPluginError> {
        self.require_available()?;
        Ok(PluginInstallationStore::open(
            root,
            self.compatibility.clone(),
        )?)
    }

    pub fn verify_package(
        &self,
        bytes: &[u8],
        trust_root: &TrustedKeyRing,
    ) -> Result<VerifiedPluginPackage, ManagedPluginError> {
        self.require_available()?;
        let package = verify_zip_package(bytes, trust_root)?;
        self.accept_verified(&package)?;
        Ok(package)
    }

    /// 已安装包由安装库重验签名与文件，本服务对确切证据应用当前宿主契约。
    pub fn accept_verified(
        &self,
        package: &VerifiedPluginPackage,
    ) -> Result<(), ManagedPluginError> {
        self.require_available()?;
        self.compatibility.check(&package.plugin().manifest)?;
        Ok(())
    }

    fn require_available(&self) -> Result<(), ManagedPluginError> {
        if self.is_available() {
            Ok(())
        } else {
            Err(ManagedPluginError::Unavailable)
        }
    }
}

impl Plugin for PluginManagerPlugin {
    type Config = HostCompatibility;
    type Input = HostCompatibility;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PluginManagerService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(PluginManagerService {
            compatibility: input.clone(),
            cancellation: ctx.cancellation(),
        }))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

mod factory;
mod inventory;
pub use factory::{Activation, Factory};
pub use inventory::{PluginInventoryPlugin, PluginInventoryService, PluginInventorySource};
