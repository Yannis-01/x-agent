use super::{Action, Manager, instance_lock_held, native_command, native_query, receipt::Receipt};
use crate::cli::{resident, resident_data_dir};
use codeagent_plugin_updates_and_operations::shared_host::HostOperation;
#[cfg(not(windows))]
use std::process::{Child, Command, Stdio};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[cfg(windows)]
#[path = "resident/windows.rs"]
mod windows;
#[cfg(windows)]
use windows::{Child, spawn};

pub(in super::super) fn run(
    command: &OsStr,
    mut args: impl Iterator<Item = OsString>,
) -> io::Result<()> {
    if command != "resident-stop" && !stdout_pipe()? {
        return Err(io::Error::other(
            "resident credentials require a private stdout pipe",
        ));
    }
    run_to(command, &mut args, &mut io::stdout().lock())
}

/// Only a fresh user gesture may consume an existing stop. Capture the revision
/// before waiting for the lifecycle lock so a newer stop always wins.
pub(in super::super) enum Open {
    Automatic,
    Interactive,
}

pub(in super::super) fn connect(dir: &Path, source: Open) -> io::Result<Connection> {
    let resume = match source {
        Open::Automatic => None,
        Open::Interactive => {
            let current = codeagent_plugin_updates_and_operations::shared_host::status(dir)?;
            (!current.control.desired_running).then_some(Intent::OpenStopped(current.revision))
        }
    };
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    run_to_with_intent(
        OsStr::new("resident-connect"),
        [OsString::from("--data-dir"), dir.as_os_str().to_owned()].into_iter(),
        &mut *bytes,
        resume,
        None,
    )?;
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Reply {
        Ready(Connection),
        Status(String),
    }
    match serde_json::from_slice(&bytes)? {
        Reply::Ready(connection) if connection.protocol == 1 => Ok(connection),
        Reply::Status(status) if status == "timeout" => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "resident startup timed out",
        )),
        _ => Err(io::Error::other("incompatible resident discovery protocol")),
    }
}

#[derive(serde::Deserialize)]
pub(in super::super) struct Connection {
    protocol: u8,
    pub address: std::net::SocketAddr,
    pub token: String,
}

impl Drop for Connection {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.token.zeroize();
    }
}

fn run_to(
    command: &OsStr,
    args: impl Iterator<Item = OsString>,
    output: &mut dyn Write,
) -> io::Result<()> {
    run_to_with_intent(command, args, output, None, None)
}

pub(in super::super) fn is_managed(dir: &Path) -> io::Result<bool> {
    Ok(Receipt::new(dir).load()?.is_some())
}

pub(in super::super) fn manage(
    dir: &Path,
    start: bool,
    expected: Option<u64>,
    expected_boot: Option<&str>,
) -> io::Result<()> {
    let mut reply = zeroize::Zeroizing::new(Vec::new());
    run_to_with_intent(
        OsStr::new(if start {
            "resident-connect"
        } else {
            "resident-stop"
        }),
        [OsString::from("--data-dir"), dir.as_os_str().to_owned()].into_iter(),
        &mut *reply,
        Some(Intent::Explicit { start, expected }),
        expected_boot,
    )?;
    if start {
        let response: serde_json::Value = serde_json::from_slice(&reply)?;
        if response.get("protocol").and_then(|value| value.as_u64()) != Some(1) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "shared host did not become ready",
            ));
        }
    }
    Ok(())
}

pub(in super::super) fn restart(dir: &Path, expected: Option<u64>) -> io::Result<()> {
    let mut output = zeroize::Zeroizing::new(Vec::new());
    run_to_with_intent(
        OsStr::new("resident-restart"),
        [OsString::from("--data-dir"), dir.as_os_str().to_owned()].into_iter(),
        &mut *output,
        Some(Intent::Explicit {
            start: true,
            expected,
        }),
        None,
    )?;
    let reply: serde_json::Value = serde_json::from_slice(&output)?;
    if reply["protocol"] != 1 {
        return Err(io::Error::other("restarted host did not become ready"));
    }
    Ok(())
}

enum Intent {
    Explicit { start: bool, expected: Option<u64> },
    OpenStopped(u64),
}

impl Intent {
    fn resolve(self, running: bool) -> Option<(bool, Option<u64>)> {
        match self {
            Self::Explicit { start, expected } => Some((start, expected)),
            // Another user may have completed the same open while we waited.
            Self::OpenStopped(_) if running => None,
            Self::OpenStopped(revision) => Some((true, Some(revision))),
        }
    }
}

fn run_to_with_intent(
    command: &OsStr,
    mut args: impl Iterator<Item = OsString>,
    output: &mut dyn Write,
    intent: Option<Intent>,
    expected_boot: Option<&str>,
) -> io::Result<()> {
    let restarting = command == "resident-restart";
    let stopping = command == "resident-stop";
    let dir = match args.next() {
        Some(flag) if flag == "--data-dir" => {
            PathBuf::from(args.next().ok_or_else(super::invalid)?)
        }
        None if stopping => {
            let path = resident_data_dir::default_data_dir()?;
            if !path.try_exists()? {
                return Ok(());
            }
            path
        }
        _ => return Err(super::invalid()),
    };
    let ensure = command == "resident-connect" || restarting;
    let startup_timeout = match args.next() {
        None => Duration::from_secs(30),
        Some(flag) if ensure && flag == "--timeout-ms" => {
            let millis = args
                .next()
                .and_then(|s| s.to_str()?.parse::<u64>().ok())
                .ok_or_else(super::invalid)?;
            Duration::from_millis(millis)
        }
        _ => return Err(super::invalid()),
    };
    let mut started = Instant::now();
    if !dir.is_absolute() || args.next().is_some() {
        return Err(super::invalid());
    }
    if ensure {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
    }
    let dir = dir.canonicalize()?;
    #[cfg(unix)]
    if Receipt::new(&dir).load()?.is_none() {
        resident::validate_private_directory(&dir)?;
    }
    let mut operation = match HostOperation::acquire(&dir, startup_timeout) {
        Err(error) if ensure && error.kind() == io::ErrorKind::TimedOut => {
            return timeout_reply(output);
        }
        result => result?,
    };
    let intent = intent.and_then(|i| i.resolve(operation.control().desired_running));
    let resuming = intent.is_some_and(|(start, _)| start) && !operation.control().desired_running;
    if resuming {
        while instance_lock_held(&dir)? {
            if started.elapsed() >= startup_timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the previous host is still draining",
                ));
            }
            wait_for_retry(started, startup_timeout);
        }
    }
    // Keep the previous stop durable if the old owner cannot drain.
    if let Some((true, expected)) = intent {
        operation.set_running(true, expected)?;
    }
    if ensure {
        operation.require_running()?;
    }
    let registered = Receipt::new(&dir).load()?;
    let managed = registered.is_some();
    let manager = if let Some(expected) = registered {
        let manager = Manager::native(&super::identity(&super::normalized_path(&dir)?))?;
        manager.verify_execution(&expected.digest, &native_query)?;
        Some(manager)
    } else {
        None
    };
    if stopping && managed && intent.is_none() {
        return Err(io::Error::other(
            "use service-stop for a registered service",
        ));
    }
    let stop_target = expected_boot
        .map(|id| resident::confirmed_stop_target(&dir, managed, id))
        .transpose()?;
    if stopping {
        operation.set_running(false, intent.and_then(|(_, revision)| revision))?;
    }
    if stopping && managed {
        // PANIC-SAFETY: managed is true only when the verified manager was constructed.
        manager.expect("registered manager").apply(
            Action::Stop,
            None,
            &native_command,
            &native_query,
        )?;
        let deadline = Instant::now() + Duration::from_secs(90);
        while instance_lock_held(&dir)? {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "shared host is still draining",
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        return Ok(());
    }
    if restarting && managed {
        return Err(io::Error::other(
            "managed hosts restart through the service manager",
        ));
    }
    if ensure && !managed && instance_lock_held(&dir)? {
        let timeout = crate::service::host_activity::drain_timeout(&dir)?;
        if let Some(handoff) = resident::request_handoff(&dir, restarting)? {
            let mut deadline = Instant::now() + timeout;
            let mut committed = false;
            while instance_lock_held(&dir)? {
                if Instant::now() >= deadline {
                    if !committed && handoff.committed_or_withdraw(&dir)? {
                        // The old host has atomically transferred the work.
                        // Allow its normal bounded shutdown to release the lock.
                        committed = true;
                        deadline = Instant::now() + Duration::from_secs(90);
                        continue;
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        if committed {
                            "handoff committed: previous host still shutting down"
                        } else {
                            "update_drain_timeout: handoff cancelled"
                        },
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // Only the verified owner can release the instance lock. Keep the
            // lifecycle lock across the entire replacement and first handshake.
            started = Instant::now();
        }
    }
    // A serving owner may cross its idle deadline after the initial probe. Until
    // a start is actually issued, every unsuccessful handshake goes back through
    // discovery under the same lifecycle lock and the original deadline.
    enum Acquisition {
        Discover,
        Starting(Child),
        ManagedStart,
    }
    let mut state = Acquisition::Discover;
    if let Some(manager) = &manager
        && instance_lock_held(&dir)?
    {
        manager.apply(Action::Status, None, &native_command, &native_query)?;
    }
    loop {
        if ensure && started.elapsed() >= startup_timeout {
            return timeout_reply(output);
        }
        match &mut state {
            Acquisition::Discover if (ensure || stopping) && !instance_lock_held(&dir)? => {
                if stopping {
                    return Ok(());
                }
                operation.require_running()?;
                state = if let Some(manager) = &manager {
                    manager.apply(Action::Start, None, &native_command, &native_query)?;
                    Acquisition::ManagedStart
                } else {
                    resident::provision(&dir)?;
                    let address = match operation.control().endpoint {
                        Some(address) => address,
                        None => {
                            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
                            let address = listener.local_addr()?;
                            operation.bind_endpoint(address)?;
                            address
                        }
                    };
                    Acquisition::Starting(spawn(&dir, address)?)
                };
                continue;
            }
            Acquisition::Starting(proc) => {
                if let Some(status) = proc.try_wait()? {
                    return Err(io::Error::other(format!(
                        "resident service exited during startup ({status})"
                    )));
                }
            }
            Acquisition::Discover | Acquisition::ManagedStart => {}
        }
        let remaining = startup_timeout.saturating_sub(started.elapsed());
        let budget = if ensure {
            remaining.min(Duration::from_millis(250))
        } else {
            Duration::from_secs(5).saturating_sub(started.elapsed())
        };
        if let Some(path) = stop_target.as_ref() {
            resident::signal_stop(path)?;
            break;
        }
        if resident::reply_to(&dir, managed, stopping, budget, output)? {
            break;
        }
        if !ensure {
            return Err(io::Error::other(
                "data directory has no ready resident service",
            ));
        }
        wait_for_retry(started, startup_timeout);
    }
    if stopping {
        let deadline = Instant::now() + Duration::from_secs(90);
        while instance_lock_held(&dir)? {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "resident service is still draining",
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}

fn timeout_reply(output: &mut dyn Write) -> io::Result<()> {
    serde_json::to_writer(output, "timeout")?;
    Ok(())
}

fn wait_for_retry(started: Instant, timeout: Duration) {
    std::thread::sleep(Duration::from_millis(50).min(timeout.saturating_sub(started.elapsed())));
}

#[cfg(not(windows))]
fn spawn(dir: &std::path::Path, address: std::net::SocketAddr) -> io::Result<Child> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("resident-run")
        .arg("--data-dir")
        .arg(dir)
        .arg("--bind")
        .arg(address.to_string())
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and takes no locks in the child.
        unsafe {
            cmd.pre_exec(|| {
                rustix::process::setsid()
                    .map(|_| ())
                    .map_err(io::Error::from)
            });
        }
    }
    cmd.spawn()
}

#[cfg(unix)]
pub(in super::super) fn stdout_pipe() -> io::Result<bool> {
    use std::os::{fd::AsFd, unix::fs::FileTypeExt};
    Ok(fs::File::from(io::stdout().as_fd().try_clone_to_owned()?)
        .metadata()?
        .file_type()
        .is_fifo())
}
#[cfg(windows)]
pub(in super::super) fn stdout_pipe() -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    // SAFETY: stdout retains ownership of the handle for the duration of this call.
    Ok(unsafe { GetFileType(io::stdout().as_raw_handle()) } == FILE_TYPE_PIPE)
}
