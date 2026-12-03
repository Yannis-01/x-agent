//! Trusted adapter binding shared by the standard server and the offline command.

use super::LocalService;
pub(crate) use super::hot_profile::resolve_platform_login_policy;
use codeagent_plugin_identity_and_credentials::{
    Activation, Factory, LoginProviderLease, LoginProviderPluginConfig,
    PlatformLoginCommandBinding, PlatformLoginControl, PlatformLoginPlugin,
    PlatformLoginPluginConfig,
};
use configuration_and_feature_flags_contracts::config::{PlatformLoginMode, PlatformLoginProfile};
use cordis_rs::{Context, FiberState, sdk::ServiceSlot};
use identity_and_credentials_contracts::{
    platform_login::{LoginError, LoginScope, PlatformLoginStorageKey},
    services::{LoginProvider, LoginProviderService, PlatformLoginService},
};
use std::{fs::File, io, path::Path, sync::Arc, time::Duration};

/// Implementations provided by a trusted, statically linked product entry point.
#[derive(Clone, Default)]
pub struct TrustedCoreComposition {
    provider: Option<Arc<dyn LoginProvider>>,
    storage_key: Option<Arc<PlatformLoginStorageKey>>,
}

impl TrustedCoreComposition {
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

pub(crate) struct PlatformLoginMount {
    activation: Option<Activation>,
    service: Arc<PlatformLoginService>,
    slot: ServiceSlot<LoginProviderService>,
    control: PlatformLoginControl,
    _lookup: Arc<LoginProviderLease>,
    policy: PlatformLoginProfile,
    probe_timeout: Duration,
    active_generation: Option<u64>,
    issued_generation: u64,
}

impl PlatformLoginMount {
    pub(crate) fn service(&self) -> Arc<PlatformLoginService> {
        self.service.clone()
    }

    async fn install(&mut self, provider: Arc<dyn LoginProvider>) -> io::Result<()> {
        // An optional facade can remain mounted to report a protected-store failure.
        self.service
            .status(&LoginScope::global())
            .await
            .map_err(io::Error::other)?;
        self.issued_generation = self
            .issued_generation
            .checked_add(1)
            .ok_or_else(|| io::Error::other("platform login provider generation exhausted"))?;
        let config = LoginProviderPluginConfig::new(
            provider,
            self.policy.expected_provider_id.clone(),
            self.issued_generation,
            self.probe_timeout,
        );
        let prepared = Factory
            .prepare_login_provider(config)
            .map_err(|error| self.diagnostic("provider contract rejected", &error))?;
        let revision = self.slot.status().revision();
        self.control
            .change_provider(self.active_generation, async {
                self.slot
                    .replace(revision, prepared)
                    .await
                    .map(|_| ())
                    .map_err(|error| {
                        self.diagnostic("provider activation or readiness failed", &error)
                    })
            })
            .await?;
        self.active_generation = Some(self.issued_generation);
        Ok(())
    }

    fn diagnostic(&self, reason: &str, source: &dyn std::fmt::Display) -> io::Error {
        io::Error::other(format!(
            "platform login provider {}: {reason} ({source})",
            self.policy
                .expected_provider_id
                .as_deref()
                .unwrap_or("<selected>"),
        ))
    }

    async fn disable(&mut self) -> io::Result<()> {
        if let Some(generation) = self.active_generation {
            let revision = self.slot.status().revision();
            self.control
                .change_provider(Some(generation), async {
                    self.slot
                        .disable(revision)
                        .map(|_| ())
                        .map_err(io::Error::other)
                })
                .await?;
            self.active_generation = None;
        }
        Ok(())
    }

    pub(crate) async fn close(mut self) -> io::Result<()> {
        let fenced = self.disable().await;
        let cleanup = self
            .slot
            .close()
            .await
            .into_iter()
            .try_for_each(|report| check_cleanup(report.map_err(io::Error::other)?));
        let disposed = match self.activation.take() {
            Some(activation) => activation.deactivate().await.and_then(check_cleanup),
            None => Ok(()),
        };
        fenced.and(cleanup).and(disposed)
    }
}

impl Drop for PlatformLoginMount {
    fn drop(&mut self) {
        if let Some(activation) = &self.activation {
            activation.fiber().request_dispose();
        }
    }
}

fn check_cleanup(report: cordis_rs::DisposeReport) -> io::Result<()> {
    match report.cleanup_failures.first() {
        Some(error) => Err(io::Error::other(error.clone())),
        None => Ok(()),
    }
}

pub(crate) async fn mount_platform_login(
    root: &Context,
    data_dir: &Path,
    instance_lock: Arc<File>,
    policy: &PlatformLoginProfile,
    probe_timeout: Duration,
    composition: TrustedCoreComposition,
    commands: Option<PlatformLoginCommandBinding>,
) -> io::Result<PlatformLoginMount> {
    let slot = ServiceSlot::new(root.clone());
    let source = slot.clone();
    let lookup: Arc<LoginProviderLease> =
        Arc::new(move || source.lease().map_err(|_| LoginError::ProviderUnavailable));
    let control = PlatformLoginControl::default();
    let config = PlatformLoginPluginConfig::new(
        data_dir.to_owned(),
        Arc::downgrade(&lookup),
        instance_lock,
        composition.storage_key,
        control.clone(),
    )
    .with_profile(policy.clone())
    .with_commands(commands);
    let activation = Factory.activate(root, PlatformLoginPlugin, config).await?;
    let service = match active_facade(root, &activation) {
        Ok(service) => service,
        Err(error) => {
            let _ = activation.deactivate().await;
            return Err(error);
        }
    };
    let mut mount = PlatformLoginMount {
        activation: Some(activation),
        service,
        slot,
        control,
        _lookup: lookup,
        policy: policy.clone(),
        probe_timeout,
        issued_generation: 0,
        active_generation: None,
    };
    let readiness = match composition.provider {
        Some(provider) => mount.install(provider).await,
        None => Err(mount.diagnostic(
            "no trusted provider bound",
            &LoginError::ProviderUnavailable,
        )),
    };
    if let Err(error) = readiness {
        if policy.mode == PlatformLoginMode::Required {
            let _ = mount.close().await;
            return Err(error);
        }
        if policy.expected_provider_id.is_some() {
            tracing::warn!("configured platform login provider unavailable");
        }
    }
    Ok(mount)
}

fn active_facade(root: &Context, activation: &Activation) -> io::Result<Arc<PlatformLoginService>> {
    if activation.fiber().state().state != FiberState::Active {
        return Err(io::Error::other("platform login facade did not activate"));
    }
    root.lookup_service::<PlatformLoginService>()
        .map_err(io::Error::other)
}

impl LocalService {
    /// Open the platform login facade mounted in this instance.
    pub fn platform_login(&self) -> Option<Arc<PlatformLoginService>> {
        self.platform_login
            .as_ref()
            .map(PlatformLoginMount::service)
    }

    /// Replace the trusted provider without remounting the published facade.
    pub async fn replace_platform_login_provider(
        &mut self,
        provider: Option<Arc<dyn LoginProvider>>,
    ) -> io::Result<()> {
        let mount = self
            .platform_login
            .as_mut()
            .ok_or_else(|| io::Error::other(LoginError::ProviderUnavailable))?;
        match provider {
            Some(provider) => mount.install(provider).await,
            None if mount.policy.mode == PlatformLoginMode::Required => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a required platform login provider cannot be removed",
            )),
            None => mount.disable().await,
        }
    }
}
