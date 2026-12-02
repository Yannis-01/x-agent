#[path = "../../../../../../clients/agent-client-sdk/rust/src/resident/data_dir.rs"]
mod data_dir;

use super::{Action, Manager, instance_lock_held, native_command, native_query, receipt::Receipt};
use crate::cli::resident;
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub(in super::super) fn run(
    command: &OsStr,
    mut args: impl Iterator<Item = OsString>,
) -> io::Result<()> {
    let stopping = command == "resident-stop";
    let dir = match args.next() {
        Some(flag) if flag == "--data-dir" => {
            PathBuf::from(args.next().ok_or_else(super::invalid)?)
        }
        None if stopping => {
            let path = data_dir::default_data_dir()?;
            if !path.try_exists()? {
                return Ok(());
            }
            path
        }
        _ => return Err(super::invalid()),
    };
    let ensure = command == "resident-connect";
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
    let started = Instant::now();
    if !dir.is_absolute() || args.next().is_some() {
        return Err(super::invalid());
    }
    if !stopping && !stdout_pipe()? {
        return Err(io::Error::other(
            "resident credentials require a private stdout pipe",
        ));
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
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("service-lifecycle.lock"))?;
    if ensure {
        loop {
            if started.elapsed() >= startup_timeout {
                return timeout_reply();
            }
            match lock.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => wait_for_retry(started, startup_timeout),
                Err(error) => return Err(error.into()),
            }
        }
    } else {
        lock.lock()?;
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
    if stopping && managed {
        return Err(io::Error::other(
            "use service-stop for a registered service",
        ));
    }
    let mut child = None;
    if (ensure || stopping) && !instance_lock_held(&dir)? {
        if stopping {
            return Ok(());
        }
        if started.elapsed() >= startup_timeout {
            return timeout_reply();
        }
        if let Some(manager) = manager {
            manager.apply(Action::Start, None, &native_command, &native_query)?;
        } else {
            resident::provision(&dir)?;
            child = Some(spawn(&dir)?);
        }
    } else if let Some(manager) = manager {
        manager.apply(Action::Status, None, &native_command, &native_query)?;
    }
    loop {
        if ensure && started.elapsed() >= startup_timeout {
            return timeout_reply();
        }
        if let Some(proc) = &mut child
            && let Some(status) = proc.try_wait()?
        {
            return Err(io::Error::other(format!(
                "resident service exited during startup ({status})"
            )));
        }
        if resident::reply(&dir, managed, stopping)? {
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

fn timeout_reply() -> io::Result<()> {
    serde_json::to_writer(io::stdout().lock(), "timeout")?;
    Ok(())
}

fn wait_for_retry(started: Instant, timeout: Duration) {
    std::thread::sleep(Duration::from_millis(50).min(timeout.saturating_sub(started.elapsed())));
}

fn spawn(dir: &std::path::Path) -> io::Result<Child> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("resident-run")
        .arg("--data-dir")
        .arg(dir)
        .arg("--bind")
        .arg("127.0.0.1:0")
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
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
        };
        // A job that forbids independent children must reject startup rather than
        // silently terminate a shared host when the launching application exits.
        cmd.creation_flags(CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    cmd.spawn()
}

#[cfg(unix)]
fn stdout_pipe() -> io::Result<bool> {
    use std::os::{fd::AsFd, unix::fs::FileTypeExt};
    Ok(fs::File::from(io::stdout().as_fd().try_clone_to_owned()?)
        .metadata()?
        .file_type()
        .is_fifo())
}
#[cfg(windows)]
fn stdout_pipe() -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    // SAFETY: stdout retains ownership of the handle for the duration of this call.
    Ok(unsafe { GetFileType(io::stdout().as_raw_handle()) } == FILE_TYPE_PIPE)
}
