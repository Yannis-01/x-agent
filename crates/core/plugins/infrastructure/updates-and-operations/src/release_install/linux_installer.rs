//! Authenticated Linux self-extracting upgrade installers.

use super::{InstallerKind, MAX_ARCHIVE, ReleaseLock, archive::verify_digest_signature, invalid};
use rustix::{
    fs::{Mode, OFlags, open},
    io::{Errno, FdFlags, fcntl_setfd},
    process::{
        Pid, Signal, WaitId, WaitIdOptions, getpid, getppid, kill_process_group,
        set_parent_process_death_signal, waitid,
    },
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Permissions},
    io::{self, Read, Seek},
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const EXEC_PREFIX: &str = ".codeagent-installer-exec-";
const EXEC_MARKER: &str = "owned-by-codeagent";

pub(crate) fn has_installer_header(mut source: impl Read) -> io::Result<bool> {
    let mut magic = [0; 4];
    source.read_exact(&mut magic)?;
    Ok(magic.starts_with(b"#!") || magic == *b"\x7fELF")
}

pub(crate) fn verify_signature(
    kind: InstallerKind,
    digest: &[u8; 32],
    signature: &[u8; 64],
    key: &[u8; 32],
) -> io::Result<()> {
    let domain = match kind {
        InstallerKind::LinuxX64 => b"codeagent.release-linux-x64-installer.v1\0".as_slice(),
        InstallerKind::LinuxArm64 => b"codeagent.release-linux-arm64-installer.v1\0".as_slice(),
        InstallerKind::Windows => return Err(invalid("not a Linux installer")),
    };
    verify_digest_signature(domain, digest, signature, key)
}

pub(super) fn verify(
    path: &Path,
    kind: InstallerKind,
    expected: Option<&[u8; 32]>,
    signature: &[u8; 64],
    key: &[u8; 32],
) -> io::Result<[u8; 32]> {
    let mut file = open_installer(path)?;
    if !has_installer_header(&mut file)? {
        return Err(invalid(
            "Linux installer must be an executable script or ELF file",
        ));
    }
    file.rewind()?;
    let mut hash = Sha256::new();
    if io::copy(&mut file.take(MAX_ARCHIVE + 1), &mut hash)? > MAX_ARCHIVE {
        return Err(invalid("Linux installer is too large"));
    }
    let digest = hash.finalize().into();
    if expected.is_some_and(|expected| expected != &digest) {
        return Err(invalid("Linux installer SHA-256 does not match"));
    }
    verify_signature(kind, &digest, signature, key)?;
    Ok(digest)
}

pub(super) fn run(
    staged: &Path,
    root: &Path,
    digest: &[u8; 32],
    kind: InstallerKind,
    signature: &[u8; 64],
    key: &[u8; 32],
    operation: &ReleaseLock,
) -> io::Result<()> {
    let directory = staged
        .parent()
        .ok_or_else(|| invalid("missing update directory"))?;
    // Execute a freshly verified copy kept in a private directory. Self-extracting scripts
    // can reopen their own pathname while running.
    let private = tempfile::Builder::new()
        .prefix(EXEC_PREFIX)
        .tempdir_in(directory)?;
    fs::write(private.path().join(EXEC_MARKER), b"v1")?;
    let executable = private.path().join("installer.run");
    let mut output = File::create_new(&executable)?;
    if io::copy(
        &mut open_installer(staged)?.take(MAX_ARCHIVE + 1),
        &mut output,
    )? > MAX_ARCHIVE
    {
        return Err(invalid("Linux installer is too large"));
    }
    drop(output);
    verify(&executable, kind, Some(digest), signature, key)?;
    fs::set_permissions(&executable, Permissions::from_mode(0o500))?;

    let parent = getpid();
    let operation_fd = operation.0.as_raw_fd();
    let mut command = Command::new(executable);
    command
        .arg("--upgrade")
        .env("CLI_INSTALL_DIR", root)
        .current_dir(root)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Only the child inherits the operation lock. After a launcher crash, recovery
    // cannot race a remaining installer descendant that is still using that lock.
    unsafe {
        command.pre_exec(move || {
            let fd = BorrowedFd::borrow_raw(operation_fd);
            fcntl_setfd(fd, FdFlags::empty())?;
            set_parent_process_death_signal(Some(Signal::KILL))?;
            if getppid() != Some(parent) {
                return Err(Errno::CHILD.into());
            }
            Ok(())
        })
    };
    let status = wait_installer(command.spawn()?)?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "Linux installer exited with {status}"
        )));
    }
    Ok(())
}

fn open_installer(path: &Path) -> io::Result<File> {
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file() || !(4..=MAX_ARCHIVE).contains(&metadata.len()) {
        return Err(invalid("invalid Linux installer file"));
    }
    Ok(file)
}

fn wait_installer(mut child: Child) -> io::Result<ExitStatus> {
    let group = Pid::from_child(&child);
    let started = Instant::now();
    let result = loop {
        // Retain the unreaped leader so its process-group identifier cannot be reused.
        match waitid(
            WaitId::Pid(group),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(_)) => break Ok(()),
            Ok(None) if started.elapsed() >= INSTALL_TIMEOUT => {
                break Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Linux installer timed out",
                ));
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(Errno::INTR) => continue,
            Err(error) => break Err(error.into()),
        }
    };
    match kill_process_group(group, Signal::KILL) {
        Ok(()) | Err(Errno::SRCH) => {}
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
    }
    let status = child.wait()?;
    result.map(|()| status)
}

pub(super) fn cleanup_execution_directories(updates: &Path) {
    let Ok(entries) = fs::read_dir(updates) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(EXEC_PREFIX.as_bytes())
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
            && super::strict_read(&entry.path().join(EXEC_MARKER), 2)
                .is_ok_and(|mark| mark == b"v1")
            && let Err(error) = fs::remove_dir_all(entry.path())
        {
            agent_telemetry::event!(
                Warn,
                "could not remove interrupted installer work directory"
            );
            tracing::warn!(target: "codeagent_updates", kind = ?error.kind(), "could not remove interrupted installer work directory");
        }
    }
}
