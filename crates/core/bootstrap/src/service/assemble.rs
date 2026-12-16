//! Public assembly entry and its running handle.

use std::{future::Future, io, net::SocketAddr, path::PathBuf};

use codeagent_plugin_model_custom::CustomModelConfig;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_runtime_services::shutdown::{ShutdownControl, shutdown_channel};
use tokio::sync::oneshot;

use super::{AssemblyPlanError, HostAssembly, LocalService};
use crate::{WorkerTextGateway, compose_fingerprints};

pub use codeagent_plugin_configuration_and_feature_flags::Profile as LocalServiceProfile;
pub use core_runtime_services::shutdown::{ShutdownError, ShutdownReason};

/// Launch inputs and extensions supplied by the trusted product host.
pub struct AssemblyRequest {
    data_dir: PathBuf,
    addr: SocketAddr,
    bearer: zeroize::Zeroizing<String>,
    profile: LocalServiceProfile,
    assembly: HostAssembly,
    routes: Option<super::RouteInventorySender>,
    settings_models: bool,
}

impl AssemblyRequest {
    /// Use the default local profile and built-in assembly.
    pub fn new(data_dir: impl Into<PathBuf>, addr: SocketAddr, bearer: impl Into<String>) -> Self {
        Self {
            data_dir: data_dir.into(),
            addr,
            bearer: zeroize::Zeroizing::new(bearer.into()),
            profile: LocalServiceProfile::default(),
            assembly: HostAssembly::default(),
            routes: None,
            settings_models: false,
        }
    }

    pub fn with_profile(mut self, profile: LocalServiceProfile) -> Self {
        self.profile = profile;
        self
    }

    pub fn with_assembly(mut self, assembly: HostAssembly) -> Self {
        self.assembly = assembly;
        self
    }

    /// Assemble model management and inference from local Settings.
    pub fn with_settings_models(mut self) -> Self {
        self.settings_models = true;
        self
    }

    /// Sample active plugin HTTP registrations at listener readiness.
    /// The receiver closes if startup exits before reaching that point.
    /// Host router literals and inactive 503 declarations are outside this inventory.
    pub fn observe_route_inventory(
        &mut self,
    ) -> oneshot::Receiver<io::Result<Vec<super::RegisteredRoute>>> {
        let (send, receive) = oneshot::channel();
        self.routes = Some(send);
        receive
    }

    pub(crate) async fn open(
        self,
        prepare_runtime: impl AsyncFnOnce(&mut LocalService) -> io::Result<()>,
        prepare_credentials: impl FnOnce(&LocalService) -> io::Result<()>,
    ) -> io::Result<LocalService> {
        codeagent_plugin_security_checks::validate_rules(
            self.assembly.policy_rules().iter().cloned(),
        )
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let mut service = LocalService::open_configured(
            &self.data_dir,
            self.addr,
            &self.bearer,
            &self.profile,
            self.assembly,
            prepare_runtime,
            prepare_credentials,
        )
        .await?;
        service.readiness.routes = self.routes;
        Ok(service)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AssembleError {
    #[error("invalid core assembly plan: {0}")]
    Plan(#[source] AssemblyPlanError),
    #[error("invalid core startup input: {0}")]
    Input(#[source] io::Error),
    #[error("core failed to open: {0}")]
    Open(#[source] io::Error),
    #[error("core failed before readiness: {0}")]
    Readiness(#[source] io::Error),
    #[error("core driver exited before readiness: {0}")]
    DriverExited(#[from] tokio::task::JoinError),
}

/// Owns the running core's shutdown control. Dropping it requests shutdown.
pub struct RunningCore {
    address: SocketAddr,
    shutdown: ShutdownControl,
}

impl RunningCore {
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.address)
    }

    /// Observe the driver's terminal result without requesting shutdown.
    pub async fn wait(&self) -> Result<(), ShutdownError> {
        self.shutdown.outcome().await
    }

    /// Wait for the shared driver to finish. The first shutdown request wins.
    pub async fn shutdown(&self, reason: ShutdownReason) -> Result<(), ShutdownError> {
        self.shutdown.shutdown(reason).await
    }
}

enum ServingMode {
    Product,
    Cli {
        custom_models: Option<CustomModelConfig>,
        loopback: Option<LoopbackModelProvider>,
        acp_host: bool,
    },
}

impl LocalService {
    /// Run the configured CLI host on the caller's runtime.
    pub(crate) async fn drive_cli(
        self,
        custom_models: Option<CustomModelConfig>,
        loopback: Option<LoopbackModelProvider>,
        stop: impl Future<Output = ()> + Send + 'static,
        acp_host: bool,
    ) -> io::Result<()> {
        self.drive_serving(
            ServingMode::Cli {
                custom_models,
                loopback,
                acp_host,
            },
            stop,
        )
        .await
    }

    /// Drive the selected startup path through its serving and shutdown lifecycle.
    async fn drive_serving(
        self,
        mode: ServingMode,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        let ServingMode::Cli {
            custom_models,
            loopback,
            acp_host,
        } = mode
        else {
            return Box::pin(self.serve_until(stop)).await;
        };

        let worker_provider = self.verified_worker_provider();
        let native_worker = self.verified_worker_text_tool();
        let fingerprint = compose_fingerprints(
            native_worker.as_ref().map(|tool| tool.fingerprint()),
            self.worker_executor_fingerprint(),
        );
        let gateway = WorkerTextGateway::new(self.artifact_gateway(), native_worker);
        if let Some(config) = custom_models {
            return Box::pin(self.serve_with_custom_models_inner(config, gateway, stop, acp_host))
                .await;
        }
        if self.has_online_worker_provider() {
            return Box::pin(self.serve_with_online_worker_provider(gateway, stop)).await;
        }
        match (worker_provider, loopback) {
            (Some(provider), None) => {
                Box::pin(self.serve_with_worker_model(provider, gateway, stop)).await
            }
            (None, Some(provider)) => {
                Box::pin(self.serve_with_loopback_model(provider, gateway, fingerprint, stop)).await
            }
            (None, None) => {
                Box::pin(self.serve_with_settings_models_inner(gateway, stop, acp_host)).await
            }
            (Some(_), Some(_)) => Err(io::Error::other("multiple model Providers were assembled")),
        }
    }
}

/// Assemble the local core and return when its serving path reaches readiness.
///
/// ```no_run
/// # async fn start(dir: std::path::PathBuf) -> Result<(), Box<dyn std::error::Error>> {
/// use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};
/// let core = assemble(AssemblyRequest::new(dir, "127.0.0.1:0".parse()?, "local-test-token")).await?;
/// core.shutdown(ShutdownReason::Requested).await?;
/// # Ok(())
/// # }
/// ```
pub async fn assemble(request: AssemblyRequest) -> Result<RunningCore, AssembleError> {
    let mode = if request.settings_models {
        ServingMode::Cli {
            custom_models: None,
            loopback: None,
            acp_host: false,
        }
    } else {
        ServingMode::Product
    };
    let mut service = request
        .open(async |_: &mut LocalService| Ok(()), |_| Ok(()))
        .await
        .map_err(|error| {
            if error
                .get_ref()
                .is_some_and(|source| source.is::<AssemblyPlanError>())
            {
                AssembleError::Plan(
                    *error
                        .into_inner()
                        .expect("typed plan error is present")
                        .downcast::<AssemblyPlanError>()
                        .expect("typed plan error was checked"),
                )
            } else if error.kind() == io::ErrorKind::InvalidInput {
                AssembleError::Input(error)
            } else {
                AssembleError::Open(error)
            }
        })?;
    let address = service.local_addr().map_err(AssembleError::Open)?;
    let (ready, readiness) = oneshot::channel();
    service.readiness.assembly = Some(ready);
    let (shutdown, mut driver) = shutdown_channel();
    let serving = tokio::spawn(async move {
        let (stop, stopped) = oneshot::channel();
        let mut serving = Box::pin(service.drive_serving(mode, async move {
            let _ = stopped.await;
        }));
        let result = tokio::select! {
            result = &mut serving => result,
            reason = driver.requested() => {
                tracing::debug!(?reason, "Core shutdown requested");
                let _ = stop.send(());
                serving.await
            }
        };
        driver.finish(
            result
                .as_ref()
                .map(|_| ())
                .map_err(super::shutdown::outcome),
        );
        result
    });
    // The handle is the only request sender. Cancelling this wait closes the
    // request channel, waking the driver and preserving the serving cleanup path.
    if readiness.await.is_err() {
        return Err(AssembleError::Readiness(
            serving
                .await?
                .err()
                .unwrap_or_else(|| io::Error::other("core stopped before publishing readiness")),
        ));
    }
    Ok(RunningCore { address, shutdown })
}
