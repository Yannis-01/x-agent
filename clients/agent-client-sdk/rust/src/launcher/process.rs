use super::{
    LaunchError, Logger, ReadyServer, ServerOptions,
    events::{LogLevel, log_instance},
    health,
};
use crate::{ClientOptions, runtime::Client};
use serde::Deserialize;
use std::{
    collections::VecDeque,
    env, io,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStderr, ChildStdout, Command},
    task::JoinHandle,
    time::{Instant, timeout, timeout_at},
};

const READY_TIMEOUT_MS: u64 = 120_000;
// The host allows up to 60 seconds to drain. Leave time for final persistence.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(75);
const SHUTDOWN_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const STDERR_TAIL_BYTES: usize = 16_000;
const STDERR_TAIL_CHARS: usize = 4_000;
const KERNEL_PREFIX: &[u8] = b"\x1eKERNEL\x1e";

type StderrTail = Arc<Mutex<VecDeque<u8>>>;

pub(super) struct Running {
    child: Arc<tokio::sync::Mutex<ManagedChild>>,
    monitor: Option<JoinHandle<()>>,
    #[cfg(windows)]
    _job: Option<std::os::windows::io::OwnedHandle>,
    stderr_task: JoinHandle<()>,
    stdout_task: Option<JoinHandle<()>>,
}

pub(super) struct ManagedChild {
    child: Child,
    #[cfg(unix)]
    exit: super::exit_hook::ExitRegistration,
}

impl ManagedChild {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        #[cfg(unix)]
        return self.exit.try_wait(&mut self.child);

        #[cfg(not(unix))]
        self.child.try_wait()
    }

    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut exited = signal(SignalKind::child())?;
            loop {
                // Tokio's wait reaps internally. Reap under the exit registry lock.
                if let Some(status) = self.try_wait()? {
                    return Ok(status);
                }
                if exited.recv().await.is_none() {
                    return Err(io::Error::other("Child exit notification stream closed"));
                }
            }
        }

        #[cfg(not(unix))]
        self.child.wait().await
    }

    async fn kill(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.exit.start_kill(&mut self.child)?;
            self.wait().await.map(|_| ())
        }
        #[cfg(not(unix))]
        self.child.kill().await
    }
}

#[cfg(unix)]
impl Drop for ManagedChild {
    fn drop(&mut self) {
        self.exit.dispose(&mut self.child);
    }
}

impl Running {
    pub(super) fn monitor(
        &mut self,
        ready: ReadyServer,
        config_dir: PathBuf,
        logger: Option<Logger>,
    ) {
        self.monitor = Some(tokio::spawn(health::monitor(
            self.child.clone(),
            ready,
            config_dir,
            logger,
            health::Scenario::Local,
        )));
    }

    pub(super) async fn stop(
        mut self,
        ready: &ReadyServer,
        logger: Option<&Logger>,
    ) -> Result<Option<JoinHandle<io::Result<()>>>, LaunchError> {
        self.stop_monitor().await;
        if self.child.lock().await.try_wait()?.is_none() {
            let mut options = ClientOptions::new(&ready.base_url, "", "");
            options.auth_token = Some(ready.token.clone());
            if let Ok(client) = Client::new(1, options) {
                log_instance(
                    logger,
                    LogLevel::Info,
                    "Requesting CodeAgent shutdown: POST /api/v1/server/shutdown",
                );
                let _ = timeout(SHUTDOWN_REQUEST_TIMEOUT, client.shutdown()).await;
            }
            let child = self.child.clone();
            let mut guard = child.lock().await;
            if guard.try_wait()?.is_none() {
                #[cfg(unix)]
                guard.exit.terminate()?;
                drop(guard);
                return Ok(Some(tokio::spawn(async move {
                    // Keep the pipes and platform handles alive while the child drains.
                    let running = self;
                    let mut child = running.child.lock().await;
                    match timeout(SHUTDOWN_GRACE, child.wait()).await {
                        Ok(result) => result.map(|_| ()),
                        Err(_) => child.kill().await,
                    }
                })));
            }
        }
        Ok(None)
    }

    async fn stop_monitor(&mut self) {
        if let Some(monitor) = self.monitor.take() {
            monitor.abort();
            let _ = monitor.await;
        }
    }

    pub(super) async fn terminate(&mut self) -> io::Result<()> {
        self.stop_monitor().await;
        let mut child = self.child.lock().await;
        if child.try_wait()?.is_none() {
            child.kill().await?;
        }
        Ok(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(monitor) = self.monitor.take() {
            monitor.abort();
        }
        self.stderr_task.abort();
        if let Some(task) = &self.stdout_task {
            task.abort();
        }
    }
}

#[derive(Deserialize)]
struct WireReady {
    #[serde(rename = "type")]
    kind: String,
    base_url: String,
    auth: WireAuth,
    #[serde(default)]
    version: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct WireAuth {
    token: String,
    #[serde(default)]
    scheme: Option<String>,
}

pub(super) fn ready_timeout_ms(options: &ServerOptions) -> u64 {
    options
        .timeout_ms
        .filter(|value| *value > 0)
        .or_else(|| {
            env::var("CODEAGENT3_SERVER_READY_TIMEOUT_MS")
                .ok()?
                .parse::<u64>()
                .ok()
                .filter(|value| *value > 0)
        })
        .unwrap_or(READY_TIMEOUT_MS)
}

pub(super) async fn start(options: &ServerOptions) -> Result<(ReadyServer, Running), LaunchError> {
    let timeout_ms = ready_timeout_ms(options);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    start_until(options, timeout_ms, deadline).await
}

pub(super) async fn start_until(
    options: &ServerOptions,
    timeout_ms: u64,
    deadline: Instant,
) -> Result<(ReadyServer, Running), LaunchError> {
    if Instant::now() >= deadline {
        return Err(LaunchError::Timeout {
            timeout_ms,
            stderr: String::new(),
        });
    }
    let binary = resolve_bundled_runtime(options)?;
    #[cfg(windows)]
    // std wraps .bat launchers in cmd.exe, so the Job Object below tracks the
    // wrapper process rather than the server itself.
    let batch_wrapper = binary
        .extension()
        .is_some_and(|extension| extension.to_ascii_lowercase() == "bat");
    let mut command = command(&binary, options);
    let spawn_error = |source| LaunchError::Spawn {
        path: binary,
        source,
    };
    #[cfg(unix)]
    let (child, exit) =
        super::exit_hook::ExitRegistration::spawn(&mut command).map_err(spawn_error)?;
    #[cfg(not(unix))]
    let child = command.spawn().map_err(spawn_error)?;
    let mut managed = ManagedChild {
        child,
        #[cfg(unix)]
        exit,
    };
    #[cfg(windows)]
    // A batch wrapper's descendants also belong to the job, so the binding is
    // kept: killing the job tears down the whole cmd.exe subtree.
    let job = match super::job_object::bind(&managed.child) {
        Ok(job) => Some(job),
        Err(_) => {
            log_instance(
                options.on_log.as_ref(),
                LogLevel::Warn,
                "Could not bind CodeAgent child to Windows Job Object",
            );
            None
        }
    };
    #[cfg(windows)]
    if batch_wrapper {
        log_instance(
            options.on_log.as_ref(),
            LogLevel::Warn,
            if job.is_some() {
                "Batch launcher: the Windows Job Object tracks cmd.exe (the .bat wrapper)"
            } else {
                "Batch launcher: cmd.exe (the .bat wrapper) is running without a bound Job Object"
            },
        );
    }
    let pid = managed
        .child
        .id()
        .ok_or_else(|| io::Error::other("Missing child PID"))?;
    let stdout = managed
        .child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing child stdout"))?;
    let stderr = managed
        .child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("Missing child stderr"))?;
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let ready_flag = Arc::new(AtomicBool::new(false));
    let stderr_task = tokio::spawn(drain_stderr(
        stderr,
        tail.clone(),
        ready_flag.clone(),
        options.forwards_stderr(),
    ));
    let mut running = Running {
        child: Arc::new(tokio::sync::Mutex::new(managed)),
        monitor: None,
        #[cfg(windows)]
        _job: job,
        stderr_task,
        stdout_task: None,
    };
    let mut stdout = BufReader::new(stdout);
    let ready = match timeout_at(deadline, read_ready(&mut stdout, pid, options)).await {
        Ok(Ok(Some(ready))) => ready,
        outcome => {
            let exit = running
                .child
                .lock()
                .await
                .try_wait()?
                .and_then(|status| status.code());
            running.terminate().await?;
            // A descendant may still have inherited the stderr pipe.
            let _ = timeout(Duration::from_millis(100), &mut running.stderr_task).await;
            let stderr = stderr_tail(&tail);
            return Err(match outcome {
                Err(_) => LaunchError::Timeout { timeout_ms, stderr },
                Ok(Err(error)) => LaunchError::Io(error),
                _ => LaunchError::EarlyExit {
                    status: exit,
                    stderr,
                },
            });
        }
    };
    ready_flag.store(true, Ordering::Release);
    running.stdout_task = Some(tokio::spawn(async move {
        let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
    }));
    report_version_mismatch(options.on_log.as_ref());
    Ok((ready, running))
}

async fn read_ready(
    stdout: &mut BufReader<ChildStdout>,
    pid: u32,
    options: &ServerOptions,
) -> io::Result<Option<ReadyServer>> {
    let mut bytes = Vec::new();
    while stdout.read_until(b'\n', &mut bytes).await? != 0 {
        if let Ok(frame) = serde_json::from_slice::<WireReady>(&bytes)
            && frame.kind == "codeagent.server.ready"
            && compatible_ready_address(&frame.base_url, options)
            && !frame.auth.token.is_empty()
        {
            if let Some(scheme) = frame.auth.scheme.as_deref()
                && !scheme.is_empty()
                && scheme != "bearer"
            {
                log_instance(
                    options.on_log.as_ref(),
                    LogLevel::Warn,
                    &format!("CodeAgent server ready auth scheme is {scheme:?}, expected bearer"),
                );
            }
            return Ok(Some(ReadyServer {
                base_url: frame.base_url,
                token: frame.auth.token,
                pid,
                version: frame
                    .version
                    .and_then(|value| value.as_str().map(str::to_owned)),
            }));
        }
        bytes.clear();
    }
    Ok(None)
}

fn compatible_ready_address(address: &str, options: &ServerOptions) -> bool {
    let Ok(address) = url::Url::parse(address) else {
        return false;
    };
    if !matches!(address.scheme(), "http" | "https")
        || !address.username().is_empty()
        || address.password().is_some()
        || address.query().is_some()
        || address.fragment().is_some()
        || address.path() != "/"
        || address.port_or_known_default().is_none_or(|port| port == 0)
        || (options.port == 0 && address.port().is_none())
        || (options.port != 0 && address.port_or_known_default() != Some(options.port))
    {
        return false;
    }

    use url::Host;
    let bind = options.host.as_str();
    let parsed_bind = bind
        .parse::<std::net::IpAddr>()
        .ok()
        .map(|ip| match ip {
            std::net::IpAddr::V4(ip) => Host::Ipv4(ip),
            std::net::IpAddr::V6(ip) => Host::Ipv6(ip),
        })
        .or_else(|| Host::parse(bind).ok());
    match (parsed_bind.as_ref(), address.host()) {
        (Some(Host::Ipv4(bind)), Some(Host::Ipv4(host))) if bind.is_unspecified() => {
            host.is_loopback()
        }
        (Some(Host::Ipv6(bind)), Some(Host::Ipv6(host))) if bind.is_unspecified() => {
            host.is_loopback()
        }
        (Some(Host::Ipv4(bind)), Some(Host::Ipv4(host))) => *bind == host,
        (Some(Host::Ipv6(bind)), Some(Host::Ipv6(host))) => *bind == host,
        (Some(Host::Domain(bind)), Some(Host::Domain(host))) => bind.eq_ignore_ascii_case(host),
        (Some(Host::Domain(bind)), Some(Host::Ipv4(host))) => {
            bind.eq_ignore_ascii_case("localhost") && host.is_loopback()
        }
        (Some(Host::Domain(bind)), Some(Host::Ipv6(host))) => {
            bind.eq_ignore_ascii_case("localhost") && host.is_loopback()
        }
        _ => false,
    }
}

fn command(binary: &Path, options: &ServerOptions) -> Command {
    // On Windows, std::process dispatches batch files through cmd.exe with argument escaping.
    let mut command = Command::new(binary);
    command
        .args(&options.binary_args)
        .arg("serve")
        .arg("--host")
        .arg(&options.host)
        .arg("--port")
        .arg(options.port.to_string())
        .arg("--config-dir")
        .arg(&options.config_dir)
        .current_dir(&options.cwd)
        .envs(&options.env)
        .env("CODEAGENT3_CONFIG_DIR", &options.config_dir)
        .env("CODEAGENT3_SERVER_CONFIG_ISOLATION", "1")
        .env("CODEAGENT3_LAUNCHER_PID", std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(!cfg!(unix));
    if !options
        .env
        .contains_key(std::ffi::OsStr::new("CODEAGENT3_DEFAULT_DEBUG"))
        && env::var_os("CODEAGENT3_DEFAULT_DEBUG").is_none()
        && env::args_os().any(|arg| {
            let arg = arg.to_string_lossy();
            matches!(arg.as_ref(), "--debug" | "-d" | "--debug-to-stderr" | "-D")
                || arg.starts_with("--debug=")
                || arg.starts_with("--debug-file")
        })
    {
        command.env("CODEAGENT3_DEFAULT_DEBUG", "1");
    }
    if let Some(certificate) = extra_ca(binary, options) {
        command.env("NODE_EXTRA_CA_CERTS", certificate);
    }
    if options.skip_safe_check {
        command.arg("--skip-safe-check");
    }
    if let Some(settings) = &options.settings_path {
        command.arg("--settings").arg(settings);
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    command
}

fn extra_ca(binary: &Path, options: &ServerOptions) -> Option<PathBuf> {
    let inherited = options
        .env
        .get(std::ffi::OsStr::new("NODE_EXTRA_CA_CERTS"))
        .cloned()
        .or_else(|| env::var_os("NODE_EXTRA_CA_CERTS"))
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    inherited.or_else(|| {
        binary
            .parent()?
            .ancestors()
            .take(6)
            .map(|path| path.join("custom/cert.pem"))
            .find(|path| path.is_file())
    })
}

pub fn resolve_bundled_runtime(options: &ServerOptions) -> Result<PathBuf, LaunchError> {
    if let Some(path) = &options.binary_path {
        return absolute_binary(path.clone());
    }
    if let Some(path) = env::var_os("CODEAGENT_BINARY_PATH").map(PathBuf::from)
        && path.is_file()
    {
        return absolute_binary(path);
    }
    let installed_bin = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_owned));
    for directory in configured_runtime_dirs()
        .chain(installed_bin)
        .chain(std::iter::once(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("bin"),
        ))
    {
        if let Some(candidate) = installed_runtime(&directory) {
            return absolute_binary(candidate);
        }
    }
    Err(LaunchError::BinaryNotFound)
}

/// Old product bundles can have a separate launcher named codeagent next to the actual Core.
pub(crate) fn installed_runtime(directory: &Path) -> Option<PathBuf> {
    let suffix = env::consts::EXE_SUFFIX;
    [
        format!("codeagent-core{suffix}"),
        bundled_runtime_name().to_owned(),
        format!("codeagent{suffix}"),
    ]
    .into_iter()
    .map(|name| directory.join(name))
    .find(|candidate| {
        if !candidate.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::{ffi::CString, os::unix::ffi::OsStrExt};
            let Ok(path) = CString::new(candidate.as_os_str().as_bytes()) else {
                return false;
            };
            // The path is NUL-terminated. Check access with the credentials used by spawn.
            unsafe {
                libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0
            }
        }
        #[cfg(not(unix))]
        true
    })
}

pub(crate) fn configured_runtime_dirs() -> impl Iterator<Item = PathBuf> {
    let platform_path = env::var_os("CODEAGENT_RUNTIME_ALL_DIR")
        .zip(platform_key())
        .map(|(path, key)| PathBuf::from(path).join(key));
    env::var_os("CODEAGENT_RUNTIME_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain(platform_path)
}

pub fn bundled_runtime_name() -> &'static str {
    if cfg!(windows) {
        "codeagentcli.exe"
    } else {
        "codeagentcli"
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionMismatch {
    pub sdk: String,
    pub runtime: String,
    pub platform: &'static str,
}

pub fn check_runtime_version() -> Option<VersionMismatch> {
    let platform = platform_key()?;
    let runtime = env::var("CODEAGENT_RUNTIME_VERSION").ok()?;
    let sdk = env!("CARGO_PKG_VERSION");
    (!runtime.is_empty() && sdk != runtime).then(|| VersionMismatch {
        sdk: sdk.into(),
        runtime,
        platform,
    })
}

fn platform_key() -> Option<&'static str> {
    match (env::consts::OS, env::consts::ARCH) {
        ("windows", "x86_64") => Some("win32-x64"),
        ("linux", "x86_64") => Some("linux-x64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        _ => None,
    }
}

fn report_version_mismatch(logger: Option<&Logger>) {
    if let Some(VersionMismatch {
        sdk,
        runtime,
        platform,
    }) = check_runtime_version()
    {
        log_instance(
            logger,
            LogLevel::Warn,
            &format!(
                "[codeagent3/sdk] Version mismatch: SDK v{sdk} vs runtime v{runtime} (@codeagent3/runtime-{platform}). Consider aligning versions to avoid compatibility issues."
            ),
        );
    }
}

fn absolute_binary(path: PathBuf) -> Result<PathBuf, LaunchError> {
    if !path.is_file() {
        return Err(LaunchError::InvalidBinary(path));
    }
    // Unix multicall binaries select their command from the invoked symlink name.
    #[cfg(unix)]
    let absolute = std::path::absolute(&path);
    #[cfg(not(unix))]
    let absolute = std::fs::canonicalize(&path);
    absolute.map_err(|_| LaunchError::InvalidBinary(path))
}

async fn drain_stderr(
    mut stderr: ChildStderr,
    tail: StderrTail,
    ready: Arc<AtomicBool>,
    forward_stderr: bool,
) {
    let mut output = forward_stderr.then(tokio::io::stderr);
    let mut buffer = [0; 4096];
    let mut line = Vec::new();
    while let Ok(size @ 1..) = stderr.read(&mut buffer).await {
        let data = &buffer[..size];
        if let Ok(mut tail) = tail.lock() {
            let overflow = (tail.len() + size).saturating_sub(STDERR_TAIL_BYTES);
            tail.drain(..overflow);
            tail.extend(data);
        }
        let Some(output) = output.as_mut() else {
            continue;
        };
        if ready.load(Ordering::Acquire) {
            if let Some(notification) = line.strip_prefix(KERNEL_PREFIX) {
                let _ = output.write_all(notification).await;
            }
            line.clear();
            let _ = output.write_all(data).await;
        } else {
            for chunk in data.split_inclusive(|byte| *byte == b'\n') {
                line.extend_from_slice(chunk);
                if chunk.ends_with(b"\n") {
                    if let Some(notification) = line.strip_prefix(KERNEL_PREFIX) {
                        let _ = output.write_all(notification).await;
                    }
                    line.clear();
                }
            }
        }
    }
    if let (Some(output), Some(notification)) = (output.as_mut(), line.strip_prefix(KERNEL_PREFIX))
    {
        let _ = output.write_all(notification).await;
    }
}

fn stderr_tail(tail: &StderrTail) -> String {
    let bytes = tail
        .lock()
        .map(|tail| tail.iter().copied().collect::<Vec<_>>())
        .unwrap_or_default();
    let first_byte = bytes
        .iter()
        .position(|byte| byte & 0xc0 != 0x80)
        .unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[first_byte..]);
    let first = text
        .char_indices()
        .rev()
        .nth(STDERR_TAIL_CHARS - 1)
        .map_or(0, |(index, _)| index);
    text[first..].to_owned()
}

#[cfg(test)]
#[path = "../../tests/unit/launcher/installed_runtime.rs"]
mod installed_runtime_tests;
