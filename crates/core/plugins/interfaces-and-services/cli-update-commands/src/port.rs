//! What the `update` command asks of the host.
use cordis_plugin_sdk::Service;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
};

/// What the host reports after an update attempt.
#[derive(Clone, Debug)]
pub struct UpdateReport {
    /// The version this build reports.
    pub current_version: String,
    /// The version that is available, when an update is offered.
    pub offered_version: Option<String>,
    /// The outcome of the update attempt.
    pub outcome: UpdateOutcome,
}

/// The outcome of an update attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// The build is already current.
    UpToDate,
    /// The update was downloaded and staged; it is applied on the next start.
    Staged,
    /// The update was installed; the new build is used on the next start.
    Installed,
    /// No update source is configured for this build.
    NotConfigured,
}

/// The update operations the `update` command uses.
pub trait UpdateBackend: Send + Sync + 'static {
    /// Check for an update and install it when one is offered.
    fn run(&self) -> UpdateRun;
}

/// The report an update call returned.
pub type UpdateRun = Pin<Box<dyn Future<Output = Result<UpdateReport, String>> + Send>>;

/// An update backend plus the future that retires its mount.
pub struct UpdateLease {
    backend: Arc<dyn UpdateBackend>,
    retire: Mutex<Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>>,
}

impl UpdateLease {
    /// Wrap a backend and the future that retires its mount.
    pub fn new(
        backend: Arc<dyn UpdateBackend>,
        retire: Pin<Box<dyn Future<Output = io::Result<()>> + Send>>,
    ) -> Self {
        Self {
            backend,
            retire: Mutex::new(Some(retire)),
        }
    }

    /// The mounted update backend.
    pub fn backend(&self) -> &dyn UpdateBackend {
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

/// Mounts the update facade on demand for the `update` command.
pub trait UpdateHost: Send + Sync + 'static {
    /// Open the update backend for one command invocation.
    fn open(&self) -> UpdateOpen;
}

/// Resolves when the update facade is active.
pub type UpdateOpen = Pin<Box<dyn Future<Output = Result<UpdateLease, io::Error>> + Send>>;

/// Service slot the host fills so the `update` command can mount the facade.
#[derive(Clone)]
pub struct UpdateService(Arc<dyn UpdateHost>);

impl UpdateService {
    /// Publish the host's backend.
    pub fn new(backend: impl UpdateHost) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn UpdateHost>) -> Self {
        Self(backend)
    }
    /// Mount the update facade for one command.
    pub fn open(&self) -> UpdateOpen {
        let backend = self.0.clone();
        Box::pin(async move { backend.open().await })
    }
}

impl Service for UpdateService {
    const NAME: &'static str = "codeagent.cli.updates";
}
