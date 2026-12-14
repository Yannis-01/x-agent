//! What the plugin management commands ask of the host.
use cordis_plugin_sdk::Service;
use plugin_management_contracts::PluginManagementService;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
};

/// A mounted plugin management service plus the handle that retires it.
///
/// The service stays valid for as long as the lease is alive.
pub struct PluginManagementLease {
    service: Arc<PluginManagementService>,
    retire: Mutex<Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>>,
}

impl PluginManagementLease {
    /// Wrap a service and the future that retires its mount.
    pub fn new(
        service: Arc<PluginManagementService>,
        retire: Pin<Box<dyn Future<Output = io::Result<()>> + Send>>,
    ) -> Self {
        Self {
            service,
            retire: Mutex::new(Some(retire)),
        }
    }

    /// The in-process plugin management service.
    pub fn service(&self) -> &PluginManagementService {
        &self.service
    }

    /// Retire the mount; errors are reported to the command.
    pub async fn close(self) -> io::Result<()> {
        match self.retire.into_inner().unwrap().take() {
            Some(retire) => retire.await,
            None => Ok(()),
        }
    }
}

/// One opened lease; it resolves when the business plugin is active.
pub type PluginManagementOpen =
    Pin<Box<dyn Future<Output = Result<PluginManagementLease, io::Error>> + Send>>;

/// Mounts plugin management on demand for the `plugin` commands.
pub trait PluginManagementBackend: Send + Sync + 'static {
    /// Open the service for the host's default data directory.
    fn open(&self) -> PluginManagementOpen;
}

/// Service slot the host fills so the plugin commands can mount plugin management.
#[derive(Clone)]
pub struct PluginManagementHost(Arc<dyn PluginManagementBackend>);

impl PluginManagementHost {
    /// Publish the host's backend.
    pub fn new(backend: impl PluginManagementBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn PluginManagementBackend>) -> Self {
        Self(backend)
    }
    /// Mount plugin management for one command.
    pub fn open(&self) -> PluginManagementOpen {
        let backend = self.0.clone();
        Box::pin(async move { backend.open().await })
    }
}

impl Service for PluginManagementHost {
    const NAME: &'static str = "codeagent.cli.plugin-management";
}
