//! Trusted adapter binding shared by the standard server and the offline command.

use super::LocalService;
pub(crate) use super::hot_profile::resolve_platform_login_policy;
use codeagent_plugin_identity_and_credentials::{
    Factory, LoginProviderLease, LoginProviderPluginConfig, LoginProviderService,
    PlatformLoginCommandBinding, PlatformLoginControl, PlatformLoginPlugin,
    PlatformLoginPluginConfig,
};
use codeagent_plugin_plugin_framework::BuiltinPluginHost;
use configuration_and_feature_flags_contracts::config::{PlatformLoginMode, PlatformLoginProfile};
use cordis_rs::{Context, FiberState, PreparedPlugin};
use identity_and_credentials_contracts::{
    platform_login::{LoginError, LoginScope},
    services::{LoginProvider, PlatformLoginService},
};
use std::{
    fs::File,
    future::Future,
    io,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const FACADE_ID: &str = "platform-login";
const PROVIDER_PREFIX: &str = "platform-login-provider-";

/// Owns an entry's cleanup even if startup or replacement is cancelled while
/// Loader is still completing the submitted create operation.
struct LoginEntry {
    id: Option<String>,
    loader: BuiltinPluginHost,
    executor: tokio::runtime::Handle,
}

impl LoginEntry {
    fn new(loader: BuiltinPluginHost, id: String) -> Self {
        Self {
            id: Some(id),
            loader,
            executor: tokio::runtime::Handle::current(),
        }
    }

    fn request_retire(&self) {
        if let Some(fiber) = self.loader.fiber(self.id.as_ref().unwrap()) {
            fiber.request_retire();
        }
    }

    async fn close(mut self) -> io::Result<()> {
        let id = self.id.as_ref().unwrap();
        let result = self.loader.retire(id).await;
        if result.is_ok() {
            self.id.take();
        }
        result
    }
}

impl Drop for LoginEntry {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let loader = self.loader.clone();
        self.executor.spawn(async move {
            if loader.remove(&id).await.is_err() {
                tracing::warn!("platform login Loader entry cleanup incomplete");
            }
        });
    }
}

pub use codeagent_plugin_identity_and_credentials::PlatformLoginExtension;

tokio::task_local! {
    // A trusted launcher owns this value until its login mount takes it. Tasks
    // outside this launch scope cannot claim the binding.
    static DISTRIBUTION_EXTENSION: std::cell::Cell<PlatformLoginExtension>;
}

pub(crate) async fn with_extension<T>(
    extension: PlatformLoginExtension,
    future: impl Future<Output = T>,
) -> T {
    DISTRIBUTION_EXTENSION
        .scope(std::cell::Cell::new(extension), future)
        .await
}

pub(crate) fn take_extension() -> PlatformLoginExtension {
    DISTRIBUTION_EXTENSION
        .try_with(std::cell::Cell::take)
        .unwrap_or_default()
}

/// Start a distribution with its trusted platform-login provider.
pub fn main(extension: PlatformLoginExtension) -> std::process::ExitCode {
    // Core's runtime polls the process entry future on the calling thread.
    DISTRIBUTION_EXTENSION.sync_scope(std::cell::Cell::new(extension), || {
        crate::cli::main_with_commands(crate::PRODUCT_VERSION)
    })
}

/// Run an argument list with a login extension scoped to this invocation.
pub async fn run(
    args: impl IntoIterator<Item = std::ffi::OsString>,
    extension: PlatformLoginExtension,
) -> io::Result<u8> {
    with_extension(
        extension,
        crate::cli::dispatch(args, crate::PRODUCT_VERSION),
    )
    .await
}

pub(crate) struct PlatformLoginMount {
    activation: Option<LoginEntry>,
    provider: Option<LoginEntry>,
    retiring: Vec<tokio::task::JoinHandle<io::Result<()>>>,
    loader: BuiltinPluginHost,
    root: Context,
    selected: Arc<Mutex<Option<Context>>>,
    service: Arc<PlatformLoginService>,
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
        let realm = self.root.new_realm::<LoginProviderService>();
        let view = self
            .root
            .with_realm::<LoginProviderService>(realm)
            .map_err(io::Error::other)?;
        let config = LoginProviderPluginConfig::new(
            provider,
            self.policy.expected_provider_id.clone(),
            self.issued_generation,
            self.probe_timeout,
        )
        .with_service_realm(realm);
        let prepared = Factory
            .prepare_login_provider(config)
            .map_err(|error| self.diagnostic("provider contract rejected", &error))?;
        let candidate = LoginEntry::new(
            self.loader.clone(),
            format!("{PROVIDER_PREFIX}{}", self.issued_generation),
        );
        let fiber = self
            .loader
            .install(candidate.id.as_ref().unwrap(), prepared)
            .await
            .map_err(|error| self.diagnostic("provider activation or readiness failed", &error))?;
        if fiber.state().state != FiberState::Active {
            return Err(self.diagnostic(
                "provider did not activate",
                &LoginError::ProviderUnavailable,
            ));
        }
        drop(
            view.lease_visible::<LoginProviderService>()
                .map_err(io::Error::other)?,
        );
        self.control
            .change_provider(self.active_generation, async {
                *self.selected.lock().unwrap() = Some(view);
                if let Some(previous) = &self.provider {
                    previous.request_retire();
                }
                Ok(())
            })
            .await?;
        if let Some(previous) = self.provider.replace(candidate) {
            self.retiring.push(tokio::spawn(previous.close()));
        }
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
            self.control
                .change_provider(Some(generation), async {
                    *self.selected.lock().unwrap() = None;
                    if let Some(previous) = &self.provider {
                        previous.request_retire();
                    }
                    Ok(())
                })
                .await?;
            if let Some(previous) = self.provider.take() {
                self.retiring.push(tokio::spawn(previous.close()));
            }
            self.active_generation = None;
        }
        Ok(())
    }

    pub(crate) async fn close(mut self) -> io::Result<()> {
        let fenced = self.disable().await;
        let mut cleanup = Ok(());
        if let Some(provider) = self.provider.take() {
            self.retiring.push(tokio::spawn(provider.close()));
        }
        for task in self.retiring.drain(..) {
            let result = task
                .await
                .map_err(io::Error::other)
                .and_then(|result| result);
            cleanup = cleanup.and(result);
        }
        let disposed = match self.activation.take() {
            Some(activation) => activation.close().await,
            None => Ok(()),
        };
        fenced.and(cleanup).and(disposed)
    }
}

pub(crate) async fn mount_platform_login(
    loader: BuiltinPluginHost,
    root: &Context,
    data_dir: &Path,
    instance_lock: Arc<File>,
    policy: &PlatformLoginProfile,
    probe_timeout: Duration,
    extension: PlatformLoginExtension,
    commands: Option<PlatformLoginCommandBinding>,
) -> io::Result<PlatformLoginMount> {
    let selected: Arc<Mutex<Option<Context>>> = Arc::default();
    let source = selected.clone();
    let lookup: Arc<LoginProviderLease> = Arc::new(move || {
        source
            .lock()
            .unwrap()
            .as_ref()
            .ok_or(LoginError::ProviderUnavailable)?
            .lease_visible::<LoginProviderService>()
            .map_err(|_| LoginError::ProviderUnavailable)
    });
    let control = PlatformLoginControl::default();
    let config = PlatformLoginPluginConfig::new(
        data_dir.to_owned(),
        Arc::downgrade(&lookup),
        instance_lock,
        extension.storage_key,
        control.clone(),
    )
    .with_profile(policy.clone())
    .with_commands(commands);
    let activation = LoginEntry::new(loader.clone(), FACADE_ID.into());
    let prepared =
        PreparedPlugin::prepare(PlatformLoginPlugin, config).map_err(io::Error::other)?;
    let fiber = loader.install(FACADE_ID, prepared).await?;
    let service = match active_facade(root, fiber.state().state) {
        Ok(service) => service,
        Err(error) => {
            let _ = activation.close().await;
            return Err(error);
        }
    };
    let mut mount = PlatformLoginMount {
        activation: Some(activation),
        service,
        provider: None,
        retiring: Vec::new(),
        loader,
        root: root.clone(),
        selected,
        control,
        _lookup: lookup,
        policy: policy.clone(),
        probe_timeout,
        issued_generation: 0,
        active_generation: None,
    };
    let readiness = match extension.provider {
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

fn active_facade(root: &Context, state: FiberState) -> io::Result<Arc<PlatformLoginService>> {
    if state != FiberState::Active {
        return Err(io::Error::other("platform login facade did not activate"));
    }
    let service = root
        .get::<PlatformLoginService>()
        .map_err(io::Error::other)?;
    Ok(Arc::clone(service.trace(root.clone()).original()))
}

impl LocalService {
    /// Open this service instance with the login implementation selected by its host.
    pub async fn open_with_login_extension(
        data_dir: &Path,
        addr: std::net::SocketAddr,
        bearer: &str,
        profile: &codeagent_plugin_configuration_and_feature_flags::Profile,
        extension: PlatformLoginExtension,
    ) -> io::Result<Self> {
        with_extension(
            extension,
            Self::open_with_profile(data_dir, addr, bearer, profile),
        )
        .await
    }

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
