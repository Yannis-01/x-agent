//! Stable Cordis facade for host-composed platform login.

use super::{
    LoginProviderService, PlatformLoginCommandBinding, platform_login_binding::PlatformLoginBinding,
};
use crate::platform_login::PlatformLoginCoordinator;
use configuration_and_feature_flags_contracts::config::PlatformLoginProfile;
use cordis_plugin_sdk::{Plugin, PluginRunContext, Service, ServiceLease};
use identity_and_credentials_contracts::platform_login::{LoginError, PlatformLoginStorageKey};
use identity_and_credentials_contracts::services::{LoginProvider, PlatformLoginService};
use std::{
    convert::Infallible,
    fs::File,
    future::Future,
    io,
    path::PathBuf,
    sync::{Arc, Weak},
};

/// Implementations provided by a trusted, statically linked product entry point.
#[derive(Clone, Default)]
pub struct PlatformLoginExtension {
    /// Implementation selected by this distribution.
    pub provider: Option<Arc<dyn LoginProvider>>,
    /// Optional host-supplied key for the encrypted session store.
    pub storage_key: Option<Arc<PlatformLoginStorageKey>>,
}

impl PlatformLoginExtension {
    /// Bind one platform login provider to this Core invocation.
    pub fn with_login_provider(provider: Arc<dyn LoginProvider>) -> Self {
        Self {
            provider: Some(provider),
            ..Self::default()
        }
    }

    /// Use a platform login encryption key supplied by the trusted host.
    pub fn with_platform_login_storage_key(mut self, key: PlatformLoginStorageKey) -> Self {
        self.storage_key = Some(Arc::new(key));
        self
    }
}

/// The one live lookup operation that Core's trusted host supplies to the facade.
pub type LoginProviderLease =
    dyn Fn() -> Result<ServiceLease<LoginProviderService>, LoginError> + Send + Sync;

/// Used by bootstrap to fence an outgoing provider before removing it.
#[derive(Clone, Default)]
pub struct PlatformLoginControl(Arc<PlatformLoginBinding<Weak<PlatformLoginCoordinator>>>);

impl PlatformLoginControl {
    /// Serialize provider selection with account commits, fencing the outgoing generation on success.
    pub async fn change_provider(
        &self,
        generation: Option<u64>,
        change: impl Future<Output = io::Result<()>>,
    ) -> io::Result<()> {
        let coordinator = self
            .0
            .current()
            .map_err(io::Error::other)?
            .upgrade()
            .ok_or_else(|| io::Error::other(LoginError::ProviderUnavailable))?;
        coordinator.change_provider(generation, change).await
    }
}

/// Inputs retained by trusted bootstrap for one stable facade.
pub struct PlatformLoginPluginConfig {
    commands: Option<PlatformLoginCommandBinding>,
    data_dir: PathBuf,
    lookup: Weak<LoginProviderLease>,
    instance_lock: Arc<File>,
    key: Option<Arc<PlatformLoginStorageKey>>,
    control: PlatformLoginControl,
    policy: PlatformLoginProfile,
}

impl PlatformLoginPluginConfig {
    /// Configure the stable facade while Core holds the instance lock.
    pub fn new(
        data_dir: PathBuf,
        lookup: Weak<LoginProviderLease>,
        instance_lock: Arc<File>,
        key: Option<Arc<PlatformLoginStorageKey>>,
        control: PlatformLoginControl,
    ) -> Self {
        Self {
            commands: None,
            data_dir,
            lookup,
            instance_lock,
            key,
            control,
            policy: PlatformLoginProfile::default(),
        }
    }

    /// Enable a private local command endpoint in this plugin generation.
    pub fn with_commands(mut self, commands: Option<PlatformLoginCommandBinding>) -> Self {
        self.commands = commands;
        self
    }

    /// Apply the trusted profile's provider and credential store availability policy.
    pub fn with_profile(mut self, policy: PlatformLoginProfile) -> Self {
        self.policy = policy;
        self
    }
}

/// Publishes the stable platform login facade and its public account view.
pub struct PlatformLoginPlugin;

impl Plugin for PlatformLoginPlugin {
    type Config = PlatformLoginPluginConfig;
    type Input = PlatformLoginPluginConfig;
    type PrepareError = Infallible;
    type ApplyError = LoginError;

    fn name(&self) -> &str {
        PlatformLoginService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let weak = config.lookup.clone();
        let lookup = Arc::new(move || weak.upgrade().ok_or(LoginError::ProviderUnavailable)?());
        let data_dir = config.data_dir.clone();
        let instance_lock = config.instance_lock.clone();
        let cancellation = ctx.cancellation();
        let key = config.key.clone();
        let policy = config.policy.clone();
        let coordinator = tokio::task::spawn_blocking(move || {
            PlatformLoginCoordinator::open(
                &data_dir,
                lookup,
                cancellation,
                instance_lock,
                key,
                &policy,
            )
        })
        .await
        .map_err(|_| LoginError::Storage)??;
        let service = Arc::new(coordinator.service());
        if let Some(binding) = &config.commands {
            binding.bind(&ctx, service.clone())?;
        }
        ctx.provide(service)
            .map_err(|_| LoginError::ProviderUnavailable)?;
        ctx.provide(Arc::new(coordinator.view()))
            .map_err(|_| LoginError::ProviderUnavailable)?;
        config
            .control
            .0
            .bind(&ctx, "platform login control", Arc::downgrade(&coordinator))
    }
}
