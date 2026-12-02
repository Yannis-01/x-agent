//! Initialize a dedicated release root from a signed, native first-install archive.

use super::{
    ActivationOutcome, Build, Phase, PrepareOutcome, ReleaseInstall, ReleaseLock, VerifiedArchive,
    executable::{local_directory, local_metadata},
    invalid, open_lock_file, strict_read, sync_dir, wait_for_probe, write_atomic,
};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const TRUST_FILE: &str = "release-public-key.hex";
const UNINSTALLING: &str = "uninstall.pending";
const EXPIRATION_CAPABILITY: &str = "--require-release-expiration";

/// Side-effect-free compatibility probe shared by the two release tool executables.
#[doc(hidden)]
pub const TOOL_VERSION_CHECK: &str = "--validate-release-versions";

#[doc(hidden)]
pub fn validate_tool_versions(versions: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut versions = versions.peekable();
    if versions
        .peek()
        .is_some_and(|flag| flag == EXPIRATION_CAPABILITY)
    {
        versions.next();
    }
    if versions.peek().is_none()
        || !versions.all(|version| version.to_str().is_some_and(crate::valid_release_version))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid release tool version argument",
        ));
    }
    Ok(())
}

pub(super) fn update_tool_names() -> [String; 2] {
    ["codeagent-launcher", "codeagent-updater"]
        .map(|tool| format!("{tool}{}", env::consts::EXE_SUFFIX))
}

fn tool_probe(tool: &Path, require_expiration: bool) -> Command {
    let mut probe = Command::new(tool);
    probe
        .current_dir(tool.parent().expect("release tool directory"))
        .env_remove("CODEAGENT_RELEASE_ROOT")
        .env_remove("CLI_INSTALL_DIR")
        .env_remove("CODEAGENTCLI_INSTALL_DIR")
        .arg(TOOL_VERSION_CHECK);
    if require_expiration {
        probe.arg(EXPIRATION_CAPABILITY);
    }
    probe
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum UninstallOutcome {
    Removed,
    NotInstalled,
}

struct RootTransaction {
    path: PathBuf,
    _lock: ReleaseLock,
}

impl RootTransaction {
    fn new(root: &Path) -> io::Result<Self> {
        let (parent, name) = root
            .parent()
            .zip(root.file_name())
            .filter(|_| root.is_absolute())
            .ok_or_else(|| invalid("installation requires an absolute release directory"))?;
        let parent = parent.canonicalize()?;
        let path = parent.join(name);
        let identity = Sha256::digest(path.to_string_lossy().to_lowercase().as_bytes());
        // A sibling lock survives detaching the release directory. Keep its inode stable for retries.
        let lock_file = open_lock_file(&parent.join(format!(
            ".codeagent-release-{}.lock",
            hex::encode(&identity[..16]),
        )))?;
        let lock = ReleaseLock::exclusive(lock_file)?;
        Ok(Self { path, _lock: lock })
    }

    fn parent(&self) -> &Path {
        self.path
            .parent()
            .expect("release transaction has a parent")
    }
}

impl ReleaseInstall {
    /// Open a directory published by the signed first-install transaction.
    pub fn open_managed(root: &Path) -> io::Result<Self> {
        if !root.is_absolute() || !fs::symlink_metadata(root)?.is_dir() {
            return Err(invalid("invalid managed release root"));
        }
        let root = root.canonicalize()?;
        let updates = root.join("updates");
        if read_public_key(&root)?.is_none()
            || !fs::symlink_metadata(&updates)?.is_dir()
            || !fs::symlink_metadata(root.join("versions"))?.is_dir()
        {
            return Err(invalid("directory is not a managed release installation"));
        }
        Ok(Self { root, updates })
    }

    pub fn stable_launcher(&self) -> io::Result<PathBuf> {
        let bin = self.root.join("bin");
        let launcher = bin.join(format!("codeagent-launcher{}", env::consts::EXE_SUFFIX));
        if !fs::symlink_metadata(bin)?.is_dir() || !fs::symlink_metadata(&launcher)?.is_file() {
            return Err(invalid("invalid managed release launcher"));
        }
        Ok(launcher)
    }

    pub(super) fn require_expiration_tools(&self, build: &Build) -> io::Result<()> {
        let bin = self.root.join("bin");
        for tool in update_tool_names() {
            let path = bin.join(tool);
            if local_metadata(&path)?.is_some() {
                self.require_expiration_tool(&path, build)?;
            }
        }
        Ok(())
    }

    fn require_expiration_tool(&self, tool: &Path, build: &Build) -> io::Result<()> {
        let isolated = tempfile::Builder::new()
            .prefix(".release-tool-probe-")
            .tempdir_in(&self.updates)?;
        let copy = isolated
            .path()
            .join(tool.file_name().expect("release tool name"));
        // A legacy launcher without the probe must not infer the real installation root.
        fs::copy(tool, &copy)?;
        let mut probe = tool_probe(&copy, true);
        probe.arg(&build.version);
        wait_for_probe(
            probe,
            "release expiration support; refresh the installed release tools",
        )
    }

    pub fn install(
        root: &Path,
        archive: impl Read,
        signature: &[u8; 64],
        public_key: &[u8; 32],
        expected_sha256: Option<&str>,
    ) -> io::Result<Build> {
        let transaction = RootTransaction::new(root)?;
        match fs::symlink_metadata(&transaction.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "release root already exists",
                ));
            }
        }

        let scratch = tempfile::Builder::new()
            .prefix(".codeagent-install-")
            .tempdir_in(transaction.parent())?;
        let staged = Self::open(scratch.path())?;
        staged.initialize_journal()?;
        staged.prepare(archive, signature, public_key, expected_sha256, None)?;
        let build = staged
            .status()?
            .candidate
            .ok_or_else(|| invalid("first installation has no staged build"))?;

        let stable_bin = staged.root.join("bin");
        fs::create_dir(&stable_bin)?;
        let version_bin = staged.version_dir(&build).join("bin");
        for name in update_tool_names() {
            let source = version_bin.join(&name);
            if !fs::symlink_metadata(&source).is_ok_and(|metadata| metadata.is_file()) {
                return Err(invalid(
                    "first-install archive must include the launcher and updater",
                ));
            }
            let installed = stable_bin.join(name);
            fs::copy(source, &installed)?;
            fs::OpenOptions::new()
                .write(true)
                .open(installed)?
                .sync_all()?;
        }
        if super::archive::check_staged_manifest(&staged.version_dir(&build), &build, true)? {
            for tool in update_tool_names() {
                staged.require_expiration_tool(&stable_bin.join(tool), &build)?;
            }
        }
        sync_dir(&stable_bin)?;
        write_atomic(
            &staged.root.join(TRUST_FILE),
            hex::encode(public_key).as_bytes(),
        )?;
        if staged.activate_pending()? != ActivationOutcome::Committed {
            return Err(invalid("first-install build failed its health check"));
        }

        // Publish the pointer together with the directory it names.
        let pointer = staged
            .version_pointer("current.json")?
            .filter(|pointer| pointer.build == build)
            .ok_or_else(|| invalid("first installation has no committed pointer"))?;
        staged.write_pointer_for_root("current.json", &pointer, &transaction.path)?;
        publish_new_root(&staged.root, &transaction.path)?;
        sync_dir(transaction.parent())?;
        Ok(build)
    }

    /// Refresh the trusted tools of a stopped native install and stage the signed release.
    pub fn prepare_refreshing_tools(
        root: &Path,
        archive: impl Read,
        signature: &[u8; 64],
        public_key: &[u8; 32],
        expected_sha256: Option<&str>,
    ) -> io::Result<PrepareOutcome> {
        let transaction = RootTransaction::new(root)?;
        if !local_directory(&transaction.path)? {
            return Err(invalid(
                "tool refresh requires an existing managed release root",
            ));
        }
        let install = Self::open_managed(&transaction.path)?;
        #[cfg(windows)]
        if env::current_exe()?
            .canonicalize()?
            .starts_with(&install.root)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "run the Windows tool refresh updater from outside the release directory",
            ));
        }
        let bin = install.root.join("bin");
        for directory in [&bin, &install.updates, &install.root.join("versions")] {
            if !local_directory(directory)? {
                return Err(invalid(
                    "invalid managed release directory for tool refresh",
                ));
            }
        }
        let _running = install.lock("launcher.lock")?;
        let _operation = install.operation_lock()?;
        for name in update_tool_names() {
            if local_metadata(&bin.join(name))?.is_some_and(|metadata| !metadata.is_file()) {
                return Err(invalid("invalid stable release tool"));
            }
        }
        let key = hex::encode(public_key);
        if !read_public_key(&install.root)?
            .is_some_and(|installed| installed.eq_ignore_ascii_case(&key))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "tool refresh key does not match the installed release key",
            ));
        }
        let _update = install.update_lock()?;
        let mut archive = VerifiedArchive::open(
            archive,
            signature,
            public_key,
            expected_sha256,
            &install.updates,
        )?;
        let target = archive.build();
        let (mut state, _) = install.recover_state()?;
        let current = install.bootable_current()?;
        let ready = if state.state == Phase::Staged {
            install.require_staged_payload(&state, &archive)?;
            Some(PrepareOutcome::Staged)
        } else if current.as_ref() == Some(&target) {
            if !archive.matches_existing(&install.version_dir(&target))? {
                return Err(invalid(
                    "active release payload does not match the signed archive",
                ));
            }
            Some(PrepareOutcome::NoUpdateNeeded)
        } else {
            None
        };
        let scratch = tempfile::Builder::new()
            .prefix(".release-tools-")
            .tempdir_in(&install.updates)?;
        archive.extract_update_tools(scratch.path())?;
        let source = scratch.path().join("bin");
        let known = [install.current()?, install.previous()?];
        for name in update_tool_names() {
            let mut probe = tool_probe(&source.join(&name), archive.has_expiration());
            probe
                .arg(&target.version)
                .args(known.iter().flatten().map(|build| &build.version));
            wait_for_probe(probe, &format!("{name} tool version validation"))?;
        }
        if let Some(outcome) = ready {
            archive.ensure_fresh()?;
            replace_tools(&source, &bin)?;
            return Ok(outcome);
        }

        install.begin_attempt(&mut state)?;
        install.advance(&mut state, Phase::Prechecking)?;
        install.advance(&mut state, Phase::VerifyingArtifact)?;
        let result = (|| {
            install.stage_verified_payload(&mut state, &mut archive, &target, None)?;
            archive.ensure_fresh()?;
            replace_tools(&source, &bin)?;
            install.advance(&mut state, Phase::Staged)?;
            Ok(PrepareOutcome::Staged)
        })();
        install.finish_prepare(&mut state, result)
    }

    pub fn uninstall(root: &Path) -> io::Result<UninstallOutcome> {
        let transaction = RootTransaction::new(root)?;
        let install = match Self::open_managed(&transaction.path) {
            Ok(install) => install,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && matches!(
                        fs::symlink_metadata(&transaction.path),
                        Err(ref missing) if missing.kind() == io::ErrorKind::NotFound
                    ) =>
            {
                return Ok(UninstallOutcome::NotInstalled);
            }
            Err(error) => return Err(error),
        };
        #[cfg(windows)]
        if env::current_exe()?
            .canonicalize()?
            .starts_with(&install.root)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "run the Windows uninstaller from outside the release directory",
            ));
        }
        install.verify_uninstall_footprint()?;
        if !install.uninstalling()? {
            install.prepare_uninstall()?;
        }
        let retired = tempfile::Builder::new()
            .prefix(".codeagent-uninstall-")
            .tempdir_in(transaction.parent())?;
        let contents = retired.path().join("release");
        publish_new_root(&install.root, &contents)?;
        let sync = sync_dir(transaction.parent());
        install.remove_legacy_state_after_uninstall(&contents);
        let cleanup_path = retired.path().to_owned();
        retired.close().map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "release removed; cleanup is pending at {}: {error}",
                    cleanup_path.display()
                ),
            )
        })?;
        sync?;
        Ok(UninstallOutcome::Removed)
    }

    fn prepare_uninstall(&self) -> io::Result<()> {
        let _operation = self.operation_lock()?;
        #[cfg(windows)]
        {
            let _update = self.update_lock()?;
            self.recover_state()?;
        }
        let data = self.lock_service_binding()?.data_directory()?;
        if let Some(data) = data {
            let build = self
                .current()?
                .ok_or_else(|| invalid("current release is missing"))?;
            let executable = self
                .native_executable(&build)?
                .ok_or_else(|| invalid("current release is incomplete"))?;
            // The current server owns native service registration and pins the expected root.
            let status = Command::new(executable)
                .arg("service-uninstall")
                .arg("--release-root")
                .arg(&self.root)
                .arg("--data-dir")
                .arg(data)
                .stdin(Stdio::null())
                .status()?;
            if !status.success() {
                return Err(io::Error::other("native service unregistration failed"));
            }
        }

        let binding = self.lock_service_binding()?;
        if binding.data_directory()?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "a service is still registered for this release",
            ));
        }
        let _stop = self.begin_service_stop()?;
        let _launcher = self.lock("launcher.lock")?;
        let _update = self.update_lock()?;
        // Block new mutations before closing lock handles, which Windows requires to move the root.
        write_atomic(&self.root.join(UNINSTALLING), b"v1")
    }

    fn verify_uninstall_footprint(&self) -> io::Result<()> {
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            let known = match name.to_str() {
                Some("bin" | "versions" | "updates") => kind.is_dir(),
                Some("current.json" | "previous.json" | TRUST_FILE | UNINSTALLING) => {
                    kind.is_file()
                }
                _ => false,
            };
            if !known {
                return Err(invalid(
                    "release directory contains files outside the installed layout",
                ));
            }
        }
        let tools = update_tool_names();
        for entry in fs::read_dir(self.root.join("bin"))? {
            let entry = entry?;
            if !entry.file_type()?.is_file()
                || !tools.iter().any(|tool| entry.file_name() == tool.as_str())
            {
                return Err(invalid(
                    "release bin contains files outside the installed layout",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn uninstalling(&self) -> io::Result<bool> {
        let path = self.root.join(UNINSTALLING);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
            Ok(info) if info.is_file() && info.len() == 2 && strict_read(&path, 2)? == b"v1" => {
                Ok(true)
            }
            Ok(_) => Err(invalid("invalid release uninstallation marker")),
        }
    }
}

fn replace_tools(source: &Path, bin: &Path) -> io::Result<()> {
    // Publish the launcher first so an interrupted refresh can still boot the active build.
    for name in update_tool_names() {
        fs::rename(source.join(&name), bin.join(name))?;
        sync_dir(bin)?;
    }
    Ok(())
}

pub(super) fn read_public_key(root: &Path) -> io::Result<Option<String>> {
    let path = root.join(TRUST_FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(metadata) if metadata.is_file() && metadata.len() == 64 => {}
        Ok(_) => return Err(invalid("invalid installed release public key")),
    }
    let key = String::from_utf8(strict_read(&path, 64)?)
        .map_err(|_| invalid("invalid installed release public key"))?;
    hex::decode_to_slice(&key, &mut [0; 32])
        .map_err(|_| invalid("invalid installed release public key"))?;
    Ok(Some(key))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish_new_root(source: &Path, destination: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, source, CWD, destination, RenameFlags::NOREPLACE).map_err(io::Error::from)
}

#[cfg(windows)]
fn publish_new_root(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;

    let wide_path = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let source = wide_path(source);
    let destination = wide_path(destination);
    // MoveFileW requires two terminated paths and reports an error if the destination exists.
    if unsafe { MoveFileW(source.as_ptr(), destination.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn publish_new_root(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "first installation is unavailable on this platform",
    ))
}
