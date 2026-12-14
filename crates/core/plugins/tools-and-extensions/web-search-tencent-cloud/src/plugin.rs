//! Cordis adapter: registers the Yuanbao search provider into the web seam.
//! Credentials come from the host or from the environment variables the
//! Tencent Cloud SDKs read, so a deployment reuses credentials it already keeps.

use crate::{ProviderConfig, TencentCloudSearchProvider, env_access::ENVIRONMENT};
use cordis_plugin_sdk::{
    Context, DisposeReport, FiberHandle, InjectSpec, Plugin, PluginRunContext,
};
use std::{convert::Infallible, io, sync::Arc, time::Duration};
use web_contracts::WebRuntime;

/// The environment variables the Tencent Cloud SDKs read. Either one missing
/// leaves the provider unmounted and `WebSearch` invisible.
pub const ENV_SECRET_ID: &str = "TENCENTCLOUD_SECRET_ID";
pub const ENV_SECRET_KEY: &str = "TENCENTCLOUD_SECRET_KEY";
/// Optional upper bound on the request timeout, in milliseconds.
pub const ENV_TIMEOUT_MS: &str = "TENCENTCLOUD_TIMEOUT_MS";

/// Default request timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Trusted host-supplied configuration. It deliberately has no derived
/// `Debug`: the settings carry the secret key.
#[derive(Clone)]
pub struct TencentCloudSearchConfig {
    /// Resolved credentials. `None` leaves the provider unmounted.
    pub settings: Option<TencentCloudSearchSettings>,
}

/// Resolved credentials of one provider instance.
#[derive(Clone)]
pub struct TencentCloudSearchSettings {
    pub secret_id: String,
    pub secret_key: String,
    pub timeout: Duration,
}

impl std::fmt::Debug for TencentCloudSearchConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TencentCloudSearchConfig")
            .field("configured", &self.settings.is_some())
            .finish()
    }
}

/// An unusable `TENCENTCLOUD_*` value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TencentCloudSearchError {
    #[error("{variable} must be a positive integer")]
    NotPositive { variable: &'static str },
}

impl From<TencentCloudSearchError> for io::Error {
    fn from(error: TencentCloudSearchError) -> Self {
        io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
    }
}

/// Whether the environment carries both secrets.
pub fn is_configured() -> bool {
    ENVIRONMENT
        .var(ENV_SECRET_ID)
        .is_ok_and(|value| !value.trim().is_empty())
        && ENVIRONMENT
            .var(ENV_SECRET_KEY)
            .is_ok_and(|value| !value.trim().is_empty())
}

/// Resolve credentials from the environment.
pub fn from_env() -> Result<Option<TencentCloudSearchSettings>, TencentCloudSearchError> {
    resolve(|name| ENVIRONMENT.var(name).ok())
}

/// Resolve settings from a variable source. `Ok(None)` means the credentials
/// are absent and the provider stays unmounted.
fn resolve(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<TencentCloudSearchSettings>, TencentCloudSearchError> {
    let Some(secret_id) = non_blank(lookup(ENV_SECRET_ID)) else {
        return Ok(None);
    };
    let Some(secret_key) = non_blank(lookup(ENV_SECRET_KEY)) else {
        return Ok(None);
    };
    let timeout_ms = positive_env(
        ENV_TIMEOUT_MS,
        lookup(ENV_TIMEOUT_MS).as_deref(),
        u64::try_from(DEFAULT_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
    )?;
    Ok(Some(TencentCloudSearchSettings {
        secret_id,
        secret_key,
        timeout: Duration::from_millis(timeout_ms),
    }))
}

/// A trimmed, non-blank string.
fn non_blank(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// A positive integer variable, or `fallback` when it is absent.
fn positive_env(
    variable: &'static str,
    raw: Option<&str>,
    fallback: u64,
) -> Result<u64, TencentCloudSearchError> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(fallback);
    };
    match raw.parse::<u64>() {
        Ok(value) if value > 0 => Ok(value),
        _ => Err(TencentCloudSearchError::NotPositive { variable }),
    }
}

/// Registers the Yuanbao search provider with [`WebRuntime`].
pub struct TencentCloudSearchPlugin;

impl Plugin for TencentCloudSearchPlugin {
    type Config = TencentCloudSearchConfig;
    type Input = Result<Option<TencentCloudSearchSettings>, TencentCloudSearchError>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Ok(config.settings))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<WebRuntime>()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        let settings = input.clone().map_err(io::Error::other)?;
        let Some(settings) = settings else {
            return Ok(());
        };
        let runtime = context
            .service_snapshot::<WebRuntime>()
            .map_err(io::Error::other)?;
        let provider = Arc::new(
            TencentCloudSearchProvider::new(ProviderConfig {
                secret_id: settings.secret_id,
                secret_key: settings.secret_key,
                timeout: settings.timeout,
            })
            .map_err(io::Error::other)?,
        );
        let registration = runtime
            .register_search(provider)
            .map_err(io::Error::other)?;
        // The registration is owned by this fiber: retiring the fiber drops the
        // receipt, which removes the provider from the seam.
        context
            .defer("web-search-tencent-cloud", move || async move {
                drop(registration);
                Ok::<(), std::convert::Infallible>(())
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Assembly entry for this L2 plugin: mounts its components on the host context.
pub struct Factory;

/// One successful assembly. Dropping or deactivating it withdraws that assembly.
pub struct Activation {
    handle: FiberHandle,
}

impl Factory {
    /// The logical plugin descriptor published in the core plugin catalog.
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// Reject accidental cross-L2 assembly. This is a wiring check, not an authorization credential.
    pub async fn activate<P: Plugin>(
        &self,
        context: &Context,
        component: P,
        config: P::Config,
    ) -> io::Result<Activation> {
        let source = std::any::type_name::<P>()
            .split("::")
            .next()
            .unwrap_or_default();
        if crate::DESCRIPTOR.crate_name != Some(source) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "component belongs to another logical plugin",
            ));
        }
        let handle = context
            .plugin(component, config)
            .await
            .map_err(io::Error::other)?;
        Ok(Activation { handle })
    }
}

impl Activation {
    /// The fiber handle of the mounted assembly, for host-wide draining and observation.
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }

    /// Withdraws the assembly and returns the Cordis dispose report.
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}

#[cfg(test)]
#[path = "../tests/unit/settings.rs"]
mod tests;
