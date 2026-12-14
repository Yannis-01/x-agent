//! What the `skills` commands ask of the host.
use cordis_plugin_sdk::Service;
use skill_command_contracts::SkillCatalogService as CatalogService;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
};

/// A mounted skill catalog plus the handle that retires it.
pub struct SkillLease {
    service: Arc<CatalogService>,
    retire: Mutex<Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>>,
}

impl SkillLease {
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

    /// The in-process skill catalog.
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
pub type SkillOpen = Pin<Box<dyn Future<Output = Result<SkillLease, io::Error>> + Send>>;

/// Mounts the skill catalog on demand for the `skills` commands.
pub trait SkillBackend: Send + Sync + 'static {
    /// Open the service for the host's working directory.
    fn open(&self) -> SkillOpen;
}

/// Service slot the host fills so the `skills` commands can mount the catalog.
#[derive(Clone)]
pub struct SkillService(Arc<dyn SkillBackend>);

impl SkillService {
    /// Publish the host's backend.
    pub fn new(backend: impl SkillBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn SkillBackend>) -> Self {
        Self(backend)
    }
    /// Mount the skill catalog for one command.
    pub fn open(&self) -> SkillOpen {
        let backend = self.0.clone();
        Box::pin(async move { backend.open().await })
    }
}

impl Service for SkillService {
    const NAME: &'static str = "codeagent.cli.skills";
}
