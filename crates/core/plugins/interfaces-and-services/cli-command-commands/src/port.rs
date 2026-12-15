//! What the `command` commands ask of the host.
use cordis_plugin_sdk::Service;
use skill_command_contracts::CommandCatalogService as CatalogService;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
};

/// A mounted command catalog plus the handle that retires it.
pub struct CommandLease {
    service: Arc<CatalogService>,
    retire: Mutex<Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>>,
}

impl CommandLease {
    /// Wrap a service and the future that retires its mount.
    pub fn new(
        service: Arc<CatalogService>,
        retire: Pin<Box<dyn Future<Output = io::Result<()>> + Send>>,
    ) -> Self {
        Self {
            service,
            retire: Mutex::new(Some(retire)),
        }
    }

    /// The in-process command catalog.
    pub fn service(&self) -> &CatalogService {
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
pub type CommandOpen = Pin<Box<dyn Future<Output = Result<CommandLease, io::Error>> + Send>>;

/// Mounts the command catalog on demand for the `command` commands.
pub trait CommandBackend: Send + Sync + 'static {
    /// Open the service for the host's working directory.
    fn open(&self) -> CommandOpen;
}

/// Service slot the host fills so the `command` commands can mount the catalog.
#[derive(Clone)]
pub struct CommandService(Arc<dyn CommandBackend>);

impl CommandService {
    /// Publish the host's backend.
    pub fn new(backend: impl CommandBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn CommandBackend>) -> Self {
        Self(backend)
    }
    /// Mount the command catalog for one command.
    pub fn open(&self) -> CommandOpen {
        let backend = self.0.clone();
        Box::pin(async move { backend.open().await })
    }
}

impl Service for CommandService {
    const NAME: &'static str = "codeagent.cli.commands";
}
