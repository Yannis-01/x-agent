//! What the `mcp` commands ask of the host.
use cordis_plugin_sdk::Service;
use mcp_contracts::McpService as CatalogService;
use std::{future::Future, io, pin::Pin, sync::{Arc, Mutex}};

/// A mounted MCP client plus the handle that retires it.
pub struct McpLease {
    service: Arc<CatalogService>,
    retire: Mutex<Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>>,
}

impl McpLease {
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

    /// The in-process MCP service.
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
pub type McpOpen = Pin<Box<dyn Future<Output = Result<McpLease, io::Error>> + Send>>;

/// Mounts the MCP client on demand for the `mcp` commands.
pub trait McpBackend: Send + Sync + 'static {
    /// Open the service for the host's default data directory.
    fn open(&self) -> McpOpen;
}

/// Service slot the host fills so the `mcp` commands can mount the MCP client.
#[derive(Clone)]
pub struct McpService(Arc<dyn McpBackend>);

impl McpService {
    /// Publish the host's backend.
    pub fn new(backend: impl McpBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn McpBackend>) -> Self {
        Self(backend)
    }
    /// Mount the MCP client for one command.
    pub fn open(&self) -> McpOpen {
        let backend = self.0.clone();
        Box::pin(async move { backend.open().await })
    }
}

impl Service for McpService {
    const NAME: &'static str = "codeagent.cli.mcp";
}
