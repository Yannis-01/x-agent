//! What the `sessions` and `log` commands ask of the host.
use cordis_plugin_sdk::Service;
use std::{
    future::Future,
    io,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
};

/// One entry of the session list.
#[derive(Clone, Debug)]
pub struct SessionEntry {
    /// Stable session identifier.
    pub id: String,
    /// Title, when the session has one.
    pub title: Option<String>,
    /// Working directory the session belongs to.
    pub directory: Option<String>,
    /// Unix timestamp (seconds) of the last update, when known.
    pub updated_at: Option<u64>,
    /// Number of messages, when known.
    pub message_count: Option<u64>,
    /// Transcript size in bytes, when known.
    pub file_size: Option<u64>,
}

/// The session operations the `sessions` and `log` commands use.
pub trait SessionBackend: Send + Sync + 'static {
    /// List the sessions visible from `directory`; `all` ignores the directory filter.
    fn list(&self, all: bool, directory: Option<&Path>) -> SessionList;
    /// Delete one session by id.
    fn delete(&self, id: &str) -> SessionDelete;
    /// Read one session's transcript entries as JSON lines.
    fn read_log(&self, id: &str) -> SessionLog;
}

/// The sessions a list call returned.
pub type SessionList = Pin<Box<dyn Future<Output = Result<Vec<SessionEntry>, String>> + Send>>;
/// The outcome of a delete call.
pub type SessionDelete = Pin<Box<dyn Future<Output = Result<bool, String>> + Send>>;
/// The transcript of one session, as JSON lines.
pub type SessionLog = Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>;

/// A session backend plus the future that retires its mount.
pub struct SessionLease {
    backend: Arc<dyn SessionBackend>,
    retire: Mutex<Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>>,
}

impl SessionLease {
    /// Wrap a backend and the future that retires its mount.
    pub fn new(
        backend: Arc<dyn SessionBackend>,
        retire: Pin<Box<dyn Future<Output = io::Result<()>> + Send>>,
    ) -> Self {
        Self {
            backend,
            retire: Mutex::new(Some(retire)),
        }
    }

    /// The mounted session backend.
    pub fn backend(&self) -> &dyn SessionBackend {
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

/// Mounts the session runtime on demand for the `sessions` and `log` commands.
pub trait SessionHost: Send + Sync + 'static {
    /// Open the session backend for one command invocation.
    fn open(&self) -> SessionOpen;
}

/// Resolves when the business plugins are active.
pub type SessionOpen = Pin<Box<dyn Future<Output = Result<SessionLease, io::Error>> + Send>>;

/// Service slot the host fills so the `sessions` and `log` commands can mount the runtime.
#[derive(Clone)]
pub struct SessionService(Arc<dyn SessionHost>);

impl SessionService {
    /// Publish the host's backend.
    pub fn new(backend: impl SessionHost) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn SessionHost>) -> Self {
        Self(backend)
    }
    /// Mount the session runtime for one command.
    pub fn open(&self) -> SessionOpen {
        let backend = self.0.clone();
        Box::pin(async move { backend.open().await })
    }
}

impl Service for SessionService {
    const NAME: &'static str = "codeagent.cli.sessions";
}
