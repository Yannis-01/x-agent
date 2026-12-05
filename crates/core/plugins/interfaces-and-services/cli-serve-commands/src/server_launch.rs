//! The host port the `serve` command uses to start a server in this process.
use cordis_plugin_sdk::Service;
use std::{future::Future, io, path::PathBuf, pin::Pin, sync::Arc};

/// A validated request to run the local server for an SDK launcher.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerLaunch {
    /// Directory holding this server's data; the host's resident directory when omitted.
    pub data_dir: Option<PathBuf>,
    /// Loopback listener; port 0 selects a free port.
    pub bind: std::net::SocketAddr,
    /// Optional YAML profile applied on top of the defaults.
    pub settings: Option<PathBuf>,
    /// Caller-supplied HTTP bearer token; the server generates one when absent.
    pub token: Option<String>,
}

impl std::fmt::Debug for ServerLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 令牌不进入调试输出。
        f.debug_struct("ServerLaunch")
            .field("data_dir", &self.data_dir)
            .field("bind", &self.bind)
            .field("settings", &self.settings)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

/// Why a launcher's server request is not acceptable.
#[derive(Debug)]
pub struct ServerLaunchError(pub String);

impl std::fmt::Display for ServerLaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl ServerLaunch {
    /// Validate launcher input. `host` accepts loopback IP addresses and `localhost`.
    pub fn new(
        data_dir: Option<PathBuf>,
        host: Option<&str>,
        port: Option<&str>,
        settings: Option<PathBuf>,
        token: Option<&str>,
    ) -> Result<Self, ServerLaunchError> {
        use std::net::{IpAddr, Ipv4Addr};
        let invalid = |reason: &str| ServerLaunchError(reason.to_owned());
        if data_dir
            .as_ref()
            .is_some_and(|dir| dir.as_os_str().is_empty())
        {
            return Err(invalid("--config-dir requires a path"));
        }
        let ip = match host {
            None => IpAddr::V4(Ipv4Addr::LOCALHOST),
            Some(host) => {
                let host = host
                    .strip_prefix('[')
                    .and_then(|value| value.strip_suffix(']'))
                    .unwrap_or(host);
                if host.eq_ignore_ascii_case("localhost") {
                    IpAddr::V4(Ipv4Addr::LOCALHOST)
                } else {
                    host.parse::<IpAddr>()
                        .map_err(|_| invalid("--host requires a loopback address"))?
                }
            }
        };
        if !ip.is_loopback() {
            return Err(invalid("--host requires a loopback address"));
        }
        let port = match port {
            None => 0,
            Some(port) => port
                .parse::<u16>()
                .map_err(|_| invalid("--port requires a number from 0 to 65535"))?,
        };
        if settings
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(invalid("--settings requires a path"));
        }
        if token.is_some_and(|token| token.trim().is_empty()) {
            return Err(invalid("--token requires a non-empty value"));
        }
        Ok(Self {
            data_dir,
            bind: std::net::SocketAddr::new(ip, port),
            settings,
            token: token.map(str::to_owned),
        })
    }
}

/// The server run started by the host; it resolves after the server stops.
pub type ServerRun = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

/// Starts the local server and runs it until the platform asks it to drain.
pub trait ServerLaunchBackend: Send + Sync + 'static {
    /// Serve the request in this process.
    fn launch(&self, request: ServerLaunch) -> ServerRun;
}

/// Service slot the host fills so the `serve` command can start a server.
#[derive(Clone)]
pub struct ServerLaunchService(Arc<dyn ServerLaunchBackend>);

impl ServerLaunchService {
    /// Publish the host's launcher.
    pub fn new(backend: impl ServerLaunchBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a launcher the host already shares with its process entry.
    pub fn shared(backend: Arc<dyn ServerLaunchBackend>) -> Self {
        Self(backend)
    }
    /// Start the server described by the validated request.
    pub fn launch(&self, request: ServerLaunch) -> ServerRun {
        let backend = self.0.clone();
        Box::pin(async move { backend.launch(request).await })
    }
}

impl Service for ServerLaunchService {
    const NAME: &'static str = "codeagent.cli.server-launch";
}
