//! Separate Cordis fiber for the login provider chosen by the trusted host.

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service, ServiceRealm};
use identity_and_credentials_contracts::platform_login::{
    LOGIN_PROVIDER_API_MAJOR, LoginProviderReadiness,
};
use identity_and_credentials_contracts::services::{LoginProvider, PlatformLoginService};
use std::{sync::Arc, time::Duration};

/// Provider registration used by the trusted Core composition.
pub struct LoginProviderService {
    provider: Arc<dyn LoginProvider>,
    generation: u64,
}

impl LoginProviderService {
    /// Bind a provider to the generation chosen by bootstrap.
    fn new(provider: Arc<dyn LoginProvider>, generation: u64) -> Self {
        Self {
            provider,
            generation,
        }
    }

    /// Generation used to fence all responses from this publication.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Borrow the implementation only while holding the trusted service lease.
    pub(crate) fn provider(&self) -> &dyn LoginProvider {
        self.provider.as_ref()
    }
}

impl Service for LoginProviderService {
    const NAME: &'static str = "codeagent.identity.login_provider.v1";
}

/// Inputs for one provider generation.
pub struct LoginProviderPluginConfig {
    provider: Arc<dyn LoginProvider>,
    expected_provider_id: Option<String>,
    generation: u64,
    probe_timeout: Duration,
    realm: Option<ServiceRealm>,
}

impl LoginProviderPluginConfig {
    /// Configure the provider adapter selected in the trusted composition.
    pub fn new(
        provider: Arc<dyn LoginProvider>,
        expected_provider_id: Option<String>,
        generation: u64,
        probe_timeout: Duration,
    ) -> Self {
        Self {
            provider,
            expected_provider_id,
            generation,
            probe_timeout,
            realm: None,
        }
    }

    /// Publish a staged candidate privately until the trusted host selects it.
    pub fn with_service_realm(mut self, realm: ServiceRealm) -> Self {
        self.realm = Some(realm);
        self
    }
}

/// A sanitized error at provider selection or readiness.
#[derive(Debug, thiserror::Error)]
pub enum LoginProviderMountError {
    /// Provider API or identity disagrees with the trusted configuration.
    #[error("provider contract or identifier does not match the startup policy")]
    Contract,
    /// The readiness check timed out or did not report Ready.
    #[error("provider readiness check failed")]
    Readiness,
    /// The active Cordis generation was unable to publish the service.
    #[error("provider slot publication failed")]
    Publication,
}

/// Validates and publishes one provider without beginning a user authorization.
pub struct LoginProviderPlugin;

impl Plugin for LoginProviderPlugin {
    type Config = LoginProviderPluginConfig;
    type Input = LoginProviderPluginConfig;
    type PrepareError = LoginProviderMountError;
    type ApplyError = LoginProviderMountError;

    fn name(&self) -> &str {
        LoginProviderService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        let manifest = config.provider.manifest();
        if manifest.api_major != LOGIN_PROVIDER_API_MAJOR
            || !valid_id(&manifest.provider_id)
            || manifest.authority.is_empty()
            || manifest.authority.len() > 512
            || manifest.authority.chars().any(char::is_control)
            || config
                .expected_provider_id
                .as_ref()
                .is_some_and(|expected| expected != &manifest.provider_id)
        {
            return Err(LoginProviderMountError::Contract);
        }
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<PlatformLoginService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let probe = tokio::time::timeout(config.probe_timeout, config.provider.readiness());
        tokio::select! {
            biased;
            _ = ctx.cancelled() => return Err(LoginProviderMountError::Readiness),
            result = probe => {
                if !matches!(result, Ok(Ok(LoginProviderReadiness::Ready))) {
                    return Err(LoginProviderMountError::Readiness);
                }
            }
        }
        let ctx = match config.realm {
            Some(realm) => ctx
                .with_realm::<LoginProviderService>(realm)
                .map_err(|_| LoginProviderMountError::Publication)?,
            None => ctx,
        };
        ctx.provide(Arc::new(LoginProviderService::new(
            config.provider.clone(),
            config.generation,
        )))
        .map_err(|_| LoginProviderMountError::Publication)?;
        Ok(())
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
}
