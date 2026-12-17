//! Runtime assembly inputs, serving-mode selection, and lifecycle driving.

use std::{future::Future, io, net::SocketAddr, path::PathBuf};

use codeagent_plugin_model_custom::CustomModelConfig;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use tokio::sync::oneshot;

use super::{HostAssembly, LocalService};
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

    /// Whether model management and inference should come from local Settings.
    pub fn uses_settings_models(&self) -> bool {
        self.settings_models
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

    pub async fn open(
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

/// Which host path the opened service should drive.
pub enum ServingMode {
    Product,
    Cli {
        custom_models: Option<CustomModelConfig>,
        loopback: Option<LoopbackModelProvider>,
        acp_host: bool,
    },
}

impl LocalService {
    /// Reserve the assembly readiness signal and return its receiver.
    pub fn take_assembly_readiness(&mut self) -> oneshot::Receiver<()> {
        let (send, receive) = oneshot::channel();
        self.readiness.assembly = Some(send);
        receive
    }

    /// Run the configured CLI host on the caller's runtime.
    pub async fn drive_cli(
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
    pub async fn drive_serving(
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

/// Map a serving failure to the shutdown outcome recorded by the driver.
pub fn shutdown_outcome(error: &io::Error) -> ShutdownError {
    super::shutdown::outcome(error)
}
