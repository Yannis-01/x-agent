//! What the `agents` commands ask of the host.
use cordis_plugin_sdk::Service;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
};
use subagent_management_contracts::SubagentCatalogService as CatalogService;

/// A mounted agent catalog plus the handle that retires it.
pub struct AgentLease {
    service: Arc<CatalogService>,
    retire: Mutex<Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>>,
}

impl AgentLease {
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

    /// The in-process agent catalog.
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
pub type AgentOpen = Pin<Box<dyn Future<Output = Result<AgentLease, io::Error>> + Send>>;

/// Mounts the agent catalog on demand for the `agents` commands.
pub trait AgentBackend: Send + Sync + 'static {
    /// Open the service for the host's working directory.
    fn open(&self) -> AgentOpen;
}

/// Service slot the host fills so the `agents` commands can mount the catalog.
#[derive(Clone)]
pub struct AgentService(Arc<dyn AgentBackend>);

impl AgentService {
    /// Publish the host's backend.
    pub fn new(backend: impl AgentBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn AgentBackend>) -> Self {
        Self(backend)
    }
    /// Mount the agent catalog for one command.
    pub fn open(&self) -> AgentOpen {
        let backend = self.0.clone();
        Box::pin(async move { backend.open().await })
    }
}

impl Service for AgentService {
    const NAME: &'static str = "codeagent.cli.agents";
}
