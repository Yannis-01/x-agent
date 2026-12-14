//! What the `models` command asks of the host.
use cordis_plugin_sdk::Service;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
};

/// One provider and the models it serves, as the `models` command reports them.
#[derive(Clone, Debug)]
pub struct ModelProvider {
    /// Stable provider identifier.
    pub id: String,
    /// Models the provider serves.
    pub models: Vec<String>,
    /// The provider's default model, when it has one.
    pub default_model: Option<String>,
    /// Why the provider is unavailable, when it is.
    pub unavailable_reason: Option<String>,
}

/// The model catalog operations the `models` command uses.
pub trait ModelBackend: Send + Sync + 'static {
    /// List the configured providers and their models.
    fn list(&self) -> ModelList;
}

/// The providers a list call returned.
pub type ModelList = Pin<Box<dyn Future<Output = Result<Vec<ModelProvider>, String>> + Send>>;

/// A model backend plus the future that retires its mount.
pub struct ModelLease {
    backend: Arc<dyn ModelBackend>,
    retire: Mutex<Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>>,
}

impl ModelLease {
    /// Wrap a backend and the future that retires its mount.
    pub fn new(
        backend: Arc<dyn ModelBackend>,
        retire: Pin<Box<dyn Future<Output = io::Result<()>> + Send>>,
    ) -> Self {
        Self {
            backend,
            retire: Mutex::new(Some(retire)),
        }
    }

    /// The mounted model backend.
    pub fn backend(&self) -> &dyn ModelBackend {
        self.backend.as_ref()
    }

    /// Retire the mount; errors are reported to the command.
    pub async fn close(self) -> io::Result<()> {
        match self.retire.into_inner().unwrap().take() {
            Some(retire) => retire.await,
            None => Ok(()),
        }
    }
}

/// Mounts the model catalog on demand for the `models` command.
pub trait ModelHost: Send + Sync + 'static {
    /// Open the model backend for one command invocation.
    fn open(&self) -> ModelOpen;
}

/// Resolves when the settings plugin is active.
pub type ModelOpen = Pin<Box<dyn Future<Output = Result<ModelLease, io::Error>> + Send>>;

/// Service slot the host fills so the `models` command can mount the catalog.
#[derive(Clone)]
pub struct ModelService(Arc<dyn ModelHost>);

impl ModelService {
    /// Publish the host's backend.
    pub fn new(backend: impl ModelHost) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn ModelHost>) -> Self {
        Self(backend)
    }
    /// Mount the model catalog for one command.
    pub fn open(&self) -> ModelOpen {
        let backend = self.0.clone();
        Box::pin(async move { backend.open().await })
    }
}

impl Service for ModelService {
    const NAME: &'static str = "codeagent.cli.models";
}
