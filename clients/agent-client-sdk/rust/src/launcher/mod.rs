mod early;
mod events;
#[cfg(unix)]
mod exit_hook;
mod health;
#[cfg(windows)]
mod job_object;
mod process;
pub(crate) use process::{configured_runtime_dirs, installed_runtime};

pub use early::{kill_early_spawn, start_early_spawn};
pub use events::{
    EventCallback, KillPayload, KillReason, LifecycleEvent, LifecycleEventKind, LogLevel, Logger,
    ServerSnapshot, build_kill_payload, register_event_cb, set_logger, unregister_event_cb,
};
use events::{emit, log_instance};

use crate::{ClientOptions, Directory, SdkError, v1, v2};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::time::Instant;

const RESTART_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_RESTART_FAILURES: u8 = 5;

#[derive(Clone)]
pub struct ClientCredentials {
    pub app_id: String,
    pub api_key: String,
}

/// Credentials supplied for a single client creation. Missing fields use the
/// credentials supplied at server startup.
#[derive(Clone, Default)]
pub struct ClientOverrides {
    pub app_id: Option<String>,
    pub api_key: Option<String>,
}

impl From<ClientCredentials> for ClientOverrides {
    fn from(credentials: ClientCredentials) -> Self {
        Self {
            app_id: Some(credentials.app_id),
            api_key: Some(credentials.api_key),
        }
    }
}

#[derive(Clone)]
pub struct ServerOptions {
    pub cwd: PathBuf,
    pub config_dir: PathBuf,
    pub binary_path: Option<PathBuf>,
    pub binary_args: Vec<OsString>,
    pub env: BTreeMap<OsString, OsString>,
    pub host: String,
    pub port: u16,
    pub timeout_ms: Option<u64>,
    pub skip_safe_check: bool,
    pub process_monitoring_enabled: bool,
    pub on_log: Option<Logger>,
    pub settings_path: Option<PathBuf>,
    pub directory: Option<Directory>,
    /// Default HTTP timeout for SDK clients created from this server handle.
    pub request_timeout: Option<Duration>,
    pub credentials: Option<ClientCredentials>,
}

impl ServerOptions {
    const FORWARD_STDERR_ENV: &str = "CODEAGENT3_SDK_FORWARD_STDERR";

    /// Enable forwarding child stderr after readiness (kernel notifications only before readiness).
    /// Defaults to false. Only this launch's explicit environment is consulted.
    pub fn with_forward_stderr(mut self, enabled: bool) -> Self {
        if enabled {
            self.env.insert(Self::FORWARD_STDERR_ENV.into(), "1".into());
        } else {
            self.env
                .remove(std::ffi::OsStr::new(Self::FORWARD_STDERR_ENV));
        }
        self
    }

    fn forwards_stderr(&self) -> bool {
        self.env
            .get(std::ffi::OsStr::new(Self::FORWARD_STDERR_ENV))
            .is_some_and(|value| value == "1")
    }

    pub fn with_credentials(
        mut self,
        app_id: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        self.credentials = Some(ClientCredentials {
            app_id: app_id.into(),
            api_key: api_key.into(),
        });
        self
    }

    pub fn new(cwd: impl Into<PathBuf>, config_dir: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            config_dir: config_dir.into(),
            binary_path: None,
            binary_args: Vec::new(),
            env: BTreeMap::new(),
            host: "127.0.0.1".into(),
            port: 0,
            timeout_ms: None,
            skip_safe_check: false,
            process_monitoring_enabled: true,
            on_log: None,
            settings_path: None,
            directory: None,
            request_timeout: None,
            credentials: None,
        }
    }
}

#[derive(Clone)]
pub struct ReadyServer {
    pub base_url: String,
    pub token: String,
    pub pid: u32,
    pub version: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error(
        "Cannot find CodeAgent server binary. Set CODEAGENT_BINARY_PATH or install a runtime package and set CODEAGENT_RUNTIME_DIR or CODEAGENT_RUNTIME_ALL_DIR."
    )]
    BinaryNotFound,
    #[error("CodeAgent server binary is unavailable at {0}")]
    InvalidBinary(PathBuf),
    #[error("Could not start CodeAgent server at {path}")]
    Spawn {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("Timed out waiting for CodeAgent server ready after {timeout_ms} ms. stderr: {stderr}")]
    Timeout { timeout_ms: u64, stderr: String },
    #[error("CodeAgent server exited before ready ({status:?}). stderr: {stderr}")]
    EarlyExit { status: Option<i32>, stderr: String },
    #[error("CodeAgent server process I/O failed")]
    Io(#[from] io::Error),
    #[error("CodeAgent server is closed")]
    Closed,
    #[error(
        "appId and apiKey are required. Provide them either when creating the server or when calling server.client({{ appId, apiKey }})"
    )]
    MissingCredentials,
    #[error("Restart already in progress")]
    RestartInProgress,
    #[error(transparent)]
    Client(#[from] SdkError),
}

impl LaunchError {
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Timeout { .. } => Some("timeout"),
            Self::EarlyExit { .. } => Some("server_error"),
            _ => None,
        }
    }

    pub fn details(&self) -> Option<&str> {
        match self {
            Self::Timeout { stderr, .. } | Self::EarlyExit { stderr, .. } if !stderr.is_empty() => {
                Some(stderr)
            }
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct ServerHandle {
    ready: ReadyServer,
    launcher: Arc<Launcher>,
}

struct Launcher {
    options: ServerOptions,
    stopped: crate::CancellationToken,
    state: Mutex<LauncherState>,
}

struct LauncherState {
    ready: ReadyServer,
    process: Option<process::Running>,
    restarting: bool,
    last_restart: Option<Instant>,
    restart_failures: u8,
}

struct RestartGuard<'a>(&'a Launcher);

impl Drop for RestartGuard<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().restarting = false;
    }
}

pub struct CodeAgent<C = v2::Client> {
    pub server: ServerHandle,
    pub client: C,
}

/// Starts a server using the SDK launch protocol and waits for its ready message.
pub async fn create_code_agent_server(options: ServerOptions) -> Result<ServerHandle, LaunchError> {
    let (ready, process) = early::start(&options).await?;
    let process = monitor_process(&options, &ready, process);
    let launcher = Arc::new(Launcher {
        options,
        stopped: crate::CancellationToken::new(),
        state: Mutex::new(LauncherState {
            ready: ready.clone(),
            process: Some(process),
            restarting: false,
            last_restart: None,
            restart_failures: 0,
        }),
    });
    log_instance(
        launcher.options.on_log.as_ref(),
        LogLevel::Info,
        "CodeAgent server ready",
    );
    Ok(ServerHandle { ready, launcher })
}

fn monitor_process(
    options: &ServerOptions,
    ready: &ReadyServer,
    mut process: process::Running,
) -> process::Running {
    if options.process_monitoring_enabled {
        process.monitor(
            ready.clone(),
            options.config_dir.clone(),
            options.on_log.clone(),
        );
    }
    process
}

/// Starts a server and creates its v2 client. On admission failure the child is reaped.
pub async fn create_code_agent(options: ServerOptions) -> Result<CodeAgent, LaunchError> {
    let server = create_code_agent_server(options).await?;
    match server.client(None).await {
        Ok(client) => Ok(CodeAgent { server, client }),
        Err(error) => {
            let _ = server.close().await;
            Err(error)
        }
    }
}

pub async fn create_code_agent_v1(
    options: ServerOptions,
) -> Result<CodeAgent<v1::Client>, LaunchError> {
    let server = create_code_agent_server(options).await?;
    match server.client_v1(None).await {
        Ok(client) => Ok(CodeAgent { server, client }),
        Err(error) => {
            let _ = server.close().await;
            Err(error)
        }
    }
}

pub use process::{
    VersionMismatch, bundled_runtime_name, check_runtime_version, resolve_bundled_runtime,
};

impl ServerHandle {
    /// Ready information from the launch that produced this handle.
    pub fn ready(&self) -> &ReadyServer {
        &self.ready
    }

    pub fn url(&self) -> &str {
        self.base_url()
    }
    pub fn base_url(&self) -> &str {
        &self.ready.base_url
    }
    pub fn token(&self) -> &str {
        &self.ready.token
    }
    pub fn pid(&self) -> u32 {
        self.ready.pid
    }
    pub fn cwd(&self) -> &std::path::Path {
        &self.launcher.options.cwd
    }

    pub async fn data_client_v1(
        &self,
        credentials: Option<ClientOverrides>,
    ) -> Result<v1::DataClient, LaunchError> {
        Ok(v1::create_code_agent_client_data(self.client_options(credentials)?).await?)
    }

    pub fn config_dir(&self) -> &std::path::Path {
        &self.launcher.options.config_dir
    }

    pub async fn client(
        &self,
        credentials: Option<ClientOverrides>,
    ) -> Result<v2::Client, LaunchError> {
        Ok(v2::create_code_agent_client(self.client_options(credentials)?).await?)
    }

    pub async fn client_v1(
        &self,
        credentials: Option<ClientOverrides>,
    ) -> Result<v1::Client, LaunchError> {
        Ok(v1::create_code_agent_client(self.client_options(credentials)?).await?)
    }

    pub async fn data_client(
        &self,
        credentials: Option<ClientOverrides>,
    ) -> Result<v2::DataClient, LaunchError> {
        Ok(v2::create_code_agent_client_data(self.client_options(credentials)?).await?)
    }

    fn client_options(
        &self,
        credentials: Option<ClientOverrides>,
    ) -> Result<ClientOptions, LaunchError> {
        let state = self.launcher.state.lock().unwrap();
        if self.launcher.stopped.is_cancelled() || state.process.is_none() {
            return Err(LaunchError::Closed);
        }
        let defaults = self.launcher.options.credentials.as_ref();
        let app_id = credentials
            .as_ref()
            .and_then(|value| value.app_id.as_deref())
            .or_else(|| defaults.map(|value| value.app_id.as_str()));
        let api_key = credentials
            .as_ref()
            .and_then(|value| value.api_key.as_deref())
            .or_else(|| defaults.map(|value| value.api_key.as_str()));
        let (Some(app_id), Some(api_key)) = (app_id, api_key) else {
            return Err(LaunchError::MissingCredentials);
        };
        if app_id.is_empty() || api_key.is_empty() {
            return Err(LaunchError::MissingCredentials);
        }
        let mut options = ClientOptions::new(&state.ready.base_url, app_id, api_key);
        options.auth_token = Some(state.ready.token.clone());
        options.directory = self.launcher.options.directory.clone();
        options.timeout = self.launcher.options.request_timeout;
        Ok(options)
    }

    /// Requests shutdown and signals the child. Reaping happens in the background.
    pub async fn close(&self) -> Result<(), LaunchError> {
        self.stop_child(false).await
    }

    pub(crate) async fn stop_child(&self, wait_for_exit: bool) -> Result<(), LaunchError> {
        let (process, ready) = {
            let mut state = self.launcher.state.lock().unwrap();
            self.launcher.stopped.cancel();
            (state.process.take(), state.ready.clone())
        };
        if let Some(process) = process {
            let reaper = process
                .stop(&ready, self.launcher.options.on_log.as_ref())
                .await?;
            if let (true, Some(reaper)) = (wait_for_exit, reaper) {
                reaper.await.map_err(io::Error::other)??;
            }
        }
        Ok(())
    }

    /// Restarts the server and returns its new handle.
    ///
    /// After a restart, call `new_server.client(None).await` to create a client
    /// for the new address. Clients already created keep their original address.
    pub async fn restart(&self) -> Result<Option<Self>, LaunchError> {
        let server = self.clone();
        // Launch ownership survives cancellation of the caller awaiting the result.
        tokio::spawn(async move { server.restart_owned().await })
            .await
            .map_err(io::Error::other)?
    }

    async fn restart_owned(&self) -> Result<Option<Self>, LaunchError> {
        let result = self.launcher.restart(true).await;
        if let Err(error) = &result {
            let failures = self.launcher.state.lock().unwrap().restart_failures;
            if failures > 0 && !matches!(error, LaunchError::RestartInProgress) {
                let launcher = Arc::downgrade(&self.launcher);
                let stopped = self.launcher.stopped.clone();
                tokio::spawn(async move {
                    for retry in failures..MAX_RESTART_FAILURES {
                        tokio::select! {
                            _ = stopped.cancelled() => return,
                            _ = tokio::time::sleep(Duration::from_millis(1_000u64.saturating_mul(2u64.saturating_pow(u32::from(retry.saturating_sub(1)))).min(30_000))) => {}
                        }
                        let Some(launcher) = launcher.upgrade() else {
                            return;
                        };
                        if launcher.restart(false).await.is_ok() {
                            return;
                        }
                    }
                });
            }
        }
        result
    }
}

impl Launcher {
    async fn stop_before_restart(
        &self,
        process: process::Running,
        ready: &ReadyServer,
    ) -> Result<(), LaunchError> {
        if let Some(reaping) = process.stop(ready, self.options.on_log.as_ref()).await? {
            // A replacement CodeAgentCore needs the same data-directory lock.
            tokio::select! {
                biased;
                _ = self.stopped.cancelled() => {}
                result = reaping => result.map_err(io::Error::other)??,
            }
        }
        Ok(())
    }

    async fn restart(self: &Arc<Self>, manual: bool) -> Result<Option<ServerHandle>, LaunchError> {
        let (process, ready, _guard) = {
            let mut state = self.state.lock().unwrap();
            let cooling = state
                .last_restart
                .is_some_and(|last| last.elapsed() < RESTART_COOLDOWN);
            if manual && cooling {
                drop(state);
                log_instance(
                    self.options.on_log.as_ref(),
                    LogLevel::Warn,
                    "CodeAgent restart is in cooldown",
                );
                return Ok(None);
            }
            if state.restarting {
                return if manual {
                    Err(LaunchError::RestartInProgress)
                } else {
                    Ok(None)
                };
            }
            if cooling || state.restart_failures >= MAX_RESTART_FAILURES {
                let (level, message) = if cooling {
                    (LogLevel::Warn, "CodeAgent restart is in cooldown")
                } else {
                    (LogLevel::Error, "CodeAgent restart retry limit reached")
                };
                drop(state);
                log_instance(self.options.on_log.as_ref(), level, message);
                return Ok(None);
            }
            if self.stopped.is_cancelled() {
                return Ok(None);
            }
            state.restarting = true;
            (
                state.process.take(),
                state.ready.clone(),
                RestartGuard(self),
            )
        };

        if let Some(process) = process
            && let Err(error) = self.stop_before_restart(process, &ready).await
        {
            self.state.lock().unwrap().restart_failures += 1;
            return Err(error);
        }
        if self.stopped.is_cancelled() {
            return Ok(None);
        }
        let started = tokio::select! {
            biased;
            _ = self.stopped.cancelled() => return Ok(None),
            started = process::start(&self.options) => started,
        };
        let (ready, mut process) = match started {
            Ok(started) => started,
            Err(_) if self.stopped.is_cancelled() => {
                return Ok(None);
            }
            Err(error) => {
                self.state.lock().unwrap().restart_failures += 1;
                return Err(error);
            }
        };

        {
            let mut state = self.state.lock().unwrap();
            if !self.stopped.is_cancelled() {
                state.process = Some(monitor_process(&self.options, &ready, process));
                state.ready = ready.clone();
                drop(state);
                let replacement = ServerHandle {
                    ready,
                    launcher: self.clone(),
                };
                emit(LifecycleEvent::Restart(replacement.clone()));
                let mut state = self.state.lock().unwrap();
                state.last_restart = Some(Instant::now());
                state.restart_failures = 0;
                return Ok(Some(replacement));
            }
        }
        process.terminate().await?;
        Ok(None)
    }
}
