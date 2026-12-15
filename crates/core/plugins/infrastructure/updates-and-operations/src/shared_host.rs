//! Durable intent and short-lived coordination for one local shared host.
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// 路由由共享宿主声明，请求处理器由持有启动凭据和停机信号的宿主挂载。
pub mod routes {
    use agent_plugin_http::Version;
    use std::io;

    pub const STATUS: &str = "/api/v1/host/status";
    pub const HANDSHAKE: &str = "/api/v1/host/handshake";
    pub const STOP: &str = "/api/v1/host/stop";

    /// 从内置 SDK 契约取得 Web 入口，仅常驻宿主挂载此路由。
    pub fn web_start() -> io::Result<String> {
        let version = Version::V2;
        let operation = version
            .builtin_contracts()
            .find(|route| route.id == "web.start" && route.method == "POST")
            .ok_or_else(|| io::Error::other("missing web.start POST contract"))?;
        Ok(format!("{}{}", version.prefix(), operation.path))
    }
}

const CONTROL: &str = "lifecycle.json";
const LEGACY: &str = "host-control.json";
const LAUNCH_LOCK: &str = "service-lifecycle.lock";
const OWNER_LOCK: &str = "service.lock";

/// User intent survives process exit and is independent of connection lifetime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostControl {
    /// Format version, checked before any automatic launch.
    #[serde(rename = "schema_version", alias = "format_version")]
    pub format_version: u32,
    /// Monotonic revision of the control record.
    #[serde(rename = "lifecycle_revision", alias = "revision")]
    pub revision: u64,
    /// Explicit shutdown is distinct from idle exit or crash.
    #[serde(default)]
    pub stop_reason: Option<StopReason>,
    /// False after an explicit stop, until an explicit start.
    pub desired_running: bool,
    /// Stable loopback endpoint, allocated on the first launch.
    pub endpoint: Option<SocketAddr>,
}

/// Persistent reasons that prohibit automatic restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    /// An authorized user explicitly requested shutdown.
    UserStop,
}

impl Default for HostControl {
    fn default() -> Self {
        Self {
            format_version: 1,
            revision: 0,
            stop_reason: None,
            desired_running: true,
            endpoint: None,
        }
    }
}

/// Non-secret status; inspecting a missing directory creates no files.
#[derive(Clone, Debug, Serialize)]
pub struct HostStatus {
    /// Whether the state backend currently has a live owner.
    pub running: bool,
    /// Legacy CLI spelling retained for scripts using --expected-revision.
    pub revision: u64,
    /// Last durable management intent.
    #[serde(flatten)]
    pub control: HostControl,
}

/// Serializes launch, explicit intent changes and endpoint allocation.
pub struct HostOperation {
    root: PathBuf,
    _lock: File,
    control: HostControl,
}

impl HostOperation {
    /// Acquire the stable operation lock with a bounded wait.
    pub fn acquire(root: &Path, timeout: Duration) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let lock = regular_lock(&root.join(LAUNCH_LOCK), true)?;
        let started = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if started.elapsed() < timeout => {
                    std::thread::sleep(
                        Duration::from_millis(20).min(timeout.saturating_sub(started.elapsed())),
                    );
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "shared host lifecycle operation timed out",
                    ));
                }
                Err(error) => return Err(error.into()),
            }
        }
        let control = read_control(&root)?;
        Ok(Self {
            root,
            _lock: lock,
            control,
        })
    }

    /// Current intent while holding the operation lock.
    pub fn control(&self) -> &HostControl {
        &self.control
    }

    /// Automatic reconnect is never allowed to undo an explicit stop.
    pub fn require_running(&self) -> io::Result<()> {
        if self.control.desired_running {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared host explicitly stopped; use host start",
            ))
        }
    }

    /// Change explicit user intent, optionally checking the previously observed revision.
    pub fn set_running(&mut self, desired: bool, expected: Option<u64>) -> io::Result<()> {
        if expected.is_some_and(|revision| revision != self.control.revision) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "shared host lifecycle revision conflict",
            ));
        }
        if self.control.desired_running != desired {
            let mut next = self.control.clone();
            next.desired_running = desired;
            next.stop_reason = (!desired).then_some(StopReason::UserStop);
            self.commit(next)?;
        }
        Ok(())
    }

    /// Record the first selected endpoint; subsequent launches must reuse it.
    pub fn bind_endpoint(&mut self, address: SocketAddr) -> io::Result<()> {
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "shared host requires a concrete loopback endpoint",
            ));
        }
        if let Some(current) = self.control.endpoint {
            if current != address {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "shared host endpoint conflict",
                ));
            }
            return Ok(());
        }
        let mut next = self.control.clone();
        next.endpoint = Some(address);
        self.commit(next)
    }

    fn commit(&mut self, mut next: HostControl) -> io::Result<()> {
        next.revision = next
            .revision
            .checked_add(1)
            .ok_or_else(|| io::Error::other("shared host revision exhausted"))?;
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(file.as_file_mut(), &next)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(self.root.join(CONTROL))
            .map_err(|error| error.error)?;
        #[cfg(unix)]
        File::open(&self.root)?.sync_all()?;
        self.control = next;
        Ok(())
    }
}

/// Read status without creating a data directory or starting a host.
pub fn status(root: &Path) -> io::Result<HostStatus> {
    let control = read_control(root)?;
    let running = match regular_lock(&root.join(OWNER_LOCK), false) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
        Ok(lock) => match lock.try_lock() {
            Ok(()) => false,
            Err(fs::TryLockError::WouldBlock) => true,
            Err(error) => return Err(error.into()),
        },
    };
    Ok(HostStatus {
        running,
        revision: control.revision,
        control,
    })
}

fn read_control(root: &Path) -> io::Result<HostControl> {
    // Existing installations may have a v0.4 control file. Never fall back
    // when the new file is present but malformed or inaccessible.
    let (path, legacy) = match fs::symlink_metadata(root.join(CONTROL)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (root.join(LEGACY), true),
        Err(e) => return Err(e),
        Ok(_) => (root.join(CONTROL), false),
    };
    match fs::symlink_metadata(&path) {
        Err(error) if legacy && error.kind() == io::ErrorKind::NotFound => {
            return Ok(HostControl::default());
        }
        Err(error) => return Err(error),
        Ok(meta) if !meta.is_file() || meta.len() > 8192 => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid shared host control record",
            ));
        }
        _ => {}
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(8193).read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "shared host control record is too large",
        ));
    }
    let mut control: HostControl = serde_json::from_slice(&bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid shared host control record",
        )
    })?;
    if legacy && !control.desired_running {
        control.stop_reason = Some(StopReason::UserStop);
    }
    if control.format_version != 1
        || control.desired_running == control.stop_reason.is_some()
        || control
            .endpoint
            .is_some_and(|address| !address.ip().is_loopback() || address.port() == 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported shared host control record",
        ));
    }
    Ok(control)
}

fn regular_lock(path: &Path, create: bool) -> io::Result<File> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared host lock must be a regular file",
            ));
        }
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .open(path)
}
