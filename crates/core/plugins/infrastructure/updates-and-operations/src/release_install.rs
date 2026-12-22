//! Per-installation release transactions shared by the updater and launcher.

use crate::release_version::ReleaseVersion;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod archive;
mod diagnostics;
mod executable;
mod execution_lock;
mod installation;
mod installer;
mod journal;
mod legacy_state;
mod legacy_task;
#[cfg(target_os = "linux")]
pub(crate) mod linux_installer;
mod operation;
mod pointer;
mod records;
mod recovery;
mod restart;
mod retention;
mod roots;
mod service;
mod silent;
mod state_file;
mod supervision;
mod task;
#[cfg(windows)]
pub(crate) mod windows_installer;
pub(crate) use archive::{ArchiveFormat, verify_signature};
use archive::{VerifiedArchive, strict_read};
pub use installation::{TOOL_VERSION_CHECK, UninstallOutcome, validate_tool_versions};
pub(crate) use installer::InstallerKind;
pub use journal::{Phase, Status};
use pointer::{VersionPointer, valid_build_time};
pub use roots::{configured_release_root, resolve_legacy_prepare_root, resolve_tool_root};
pub use service::{ServiceBinding, ServiceStop};
#[cfg(any(windows, target_os = "linux"))]
pub(crate) use task::InstallerTask;
pub use task::{ReleaseSelection, UpdateTask, prepare_task_exit_code};

pub(crate) const MAX_ARCHIVE: u64 = 500 * 1024 * 1024;

const MARKER: &str = "install.complete";
const METADATA_LIMIT: u64 = 64 * 1024;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
const STARTUP_GRACE: Duration = Duration::from_secs(30);
const RESTART_LIMIT: u8 = 3;

struct ArchiveExpectation<'a> {
    sha256: Option<&'a str>,
    legacy_build_time: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Build {
    pub version: String,
    pub commit_id: String,
}

impl Build {
    pub fn new(version: &str, commit: &str) -> io::Result<Self> {
        if commit.len() != 40 || commit.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return Err(invalid("invalid release version or Git revision"));
        }
        Self::installed(version, commit)
    }

    fn installed(version: &str, commit: &str) -> io::Result<Self> {
        if ReleaseVersion::parse(version).is_none()
            || !(7..=40).contains(&commit.len())
            || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid("invalid release version or Git revision"));
        }
        Ok(Self {
            version: version.into(),
            commit_id: commit.into(),
        })
    }

    fn validate(&self) -> io::Result<()> {
        Self::new(&self.version, &self.commit_id).map(|_| ())
    }

    fn validate_installed(&self) -> io::Result<()> {
        Self::installed(&self.version, &self.commit_id).map(|_| ())
    }

    fn same_directory(&self, other: &Self) -> bool {
        self.version.eq_ignore_ascii_case(&other.version)
            && self.commit_id.eq_ignore_ascii_case(&other.commit_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrepareOutcome {
    Staged,
    NoUpdateNeeded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivationOutcome {
    Unchanged,
    Committed,
    RolledBack,
}

#[derive(Clone)]
pub struct ReleaseInstall {
    root: PathBuf,
    updates: PathBuf,
}

impl ReleaseInstall {
    pub fn open(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        let updates = root.join("updates");
        ensure_directory(&updates)?;
        ensure_directory(&root.join("versions"))?;
        Ok(Self { root, updates })
    }

    pub fn open_existing(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        if !root.is_dir() {
            return Err(invalid("invalid release directory"));
        }
        let updates = root.join("updates");
        for path in [&updates, &root.join("versions")] {
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.is_dir() => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
                Ok(_) => return Err(invalid("invalid release directory")),
            }
        }
        Ok(Self { root, updates })
    }

    pub fn current(&self) -> io::Result<Option<Build>> {
        Ok(self
            .version_pointer("current.json")?
            .map(|pointer| pointer.build))
    }

    pub(crate) fn bootable_current(&self) -> io::Result<Option<Build>> {
        self.bootable_pointer("current.json")
    }

    pub fn previous(&self) -> io::Result<Option<Build>> {
        Ok(self
            .version_pointer("previous.json")?
            .map(|pointer| pointer.build))
    }

    pub fn prepare(
        &self,
        archive: impl Read,
        signature: &[u8; 64],
        public_key: &[u8; 32],
        expected_sha256: Option<&str>,
        expected_build: Option<&Build>,
    ) -> io::Result<PrepareOutcome> {
        let _operation = self.operation_lock()?;
        let _lock = self.update_lock()?;
        self.prepare_verified(
            archive,
            signature,
            public_key,
            expected_sha256,
            None,
            |build| expected_build.is_none_or(|expected| expected == build),
        )
    }

    fn prepare_verified(
        &self,
        archive: impl Read,
        signature: &[u8; 64],
        public_key: &[u8; 32],
        expected_sha256: Option<&str>,
        generation: Option<u64>,
        matches_selection: impl FnOnce(&Build) -> bool,
    ) -> io::Result<PrepareOutcome> {
        if let Some(installed) = installation::read_public_key(&self.root)?
            && !installed.eq_ignore_ascii_case(&hex::encode(public_key))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "update public key does not match the installed release key",
            ));
        }
        let mut state;
        if let Some(generation) = generation {
            state = self.online_download_state(generation)?;
        } else {
            state = self.recover_state()?.0;
            if state.state == Phase::Staged {
                return self.verify_staged_archive(
                    &state,
                    archive,
                    signature,
                    public_key,
                    expected_sha256,
                    matches_selection,
                );
            }

            self.begin_attempt(&mut state)?;
            self.advance(&mut state, Phase::Prechecking)?;
        }

        let result = self.prepare_locked(
            &mut state,
            archive,
            signature,
            public_key,
            ArchiveExpectation {
                sha256: expected_sha256,
                legacy_build_time: None,
            },
            matches_selection,
        );
        self.finish_prepare(&mut state, result)
    }

    fn finish_prepare(
        &self,
        state: &mut Status,
        result: io::Result<PrepareOutcome>,
    ) -> io::Result<PrepareOutcome> {
        if let Err(error) = &result {
            state.fail(if archive::is_expired(error) {
                "release_archive_expired"
            } else {
                "prepare_failed"
            })?;
            self.save(state)?;
        }
        result
    }

    fn verify_staged_archive(
        &self,
        state: &Status,
        archive: impl Read,
        signature: &[u8; 64],
        public_key: &[u8; 32],
        expected_sha256: Option<&str>,
        matches_selection: impl FnOnce(&Build) -> bool,
    ) -> io::Result<PrepareOutcome> {
        let archive = VerifiedArchive::open(
            archive,
            signature,
            public_key,
            expected_sha256,
            &self.updates,
        )?;
        let build = archive.build();
        if !matches_selection(&build) {
            return Err(invalid("release ZIP does not match the selected build"));
        }
        self.require_staged_payload(state, &archive)?;
        Ok(PrepareOutcome::Staged)
    }

    fn require_staged_payload(&self, state: &Status, archive: &VerifiedArchive) -> io::Result<()> {
        let build = archive.build();
        if state.candidate.as_ref() == Some(&build)
            && self.native_executable(&build)?.is_some()
            && archive.matches_existing(&self.version_dir(&build))?
        {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "a different update is already staged",
            ))
        }
    }

    fn prepare_locked(
        &self,
        state: &mut Status,
        archive: impl Read,
        signature: &[u8; 64],
        public_key: &[u8; 32],
        expected: ArchiveExpectation<'_>,
        matches_selection: impl FnOnce(&Build) -> bool,
    ) -> io::Result<PrepareOutcome> {
        self.advance(state, Phase::VerifyingArtifact)?;
        let mut archive = VerifiedArchive::open(
            archive,
            signature,
            public_key,
            expected.sha256,
            &self.updates,
        )?;
        let target_build = archive.build();
        if !matches_selection(&target_build) {
            return Err(invalid("release ZIP does not match the selected build"));
        }
        if state.confirmed.as_ref() == Some(&target_build) {
            self.advance(state, Phase::Idle)?;
            return Ok(PrepareOutcome::NoUpdateNeeded);
        }

        if archive.has_expiration() {
            self.require_expiration_tools(&target_build)?;
        }
        self.stage_verified_payload(
            state,
            &mut archive,
            &target_build,
            expected.legacy_build_time,
        )?;
        self.advance(state, Phase::Staged)?;
        Ok(PrepareOutcome::Staged)
    }

    fn stage_verified_payload(
        &self,
        state: &mut Status,
        archive: &mut VerifiedArchive,
        target_build: &Build,
        legacy_build_time: Option<&str>,
    ) -> io::Result<()> {
        state.candidate_sha256 = Some(hex::encode(archive.digest()));
        state.manifest_required = true;
        if let Some(build_time) = archive
            .build_time()
            .or_else(|| legacy_build_time.filter(|time| valid_build_time(time)))
        {
            self.record_staged_build_time(state.generation, target_build, build_time)?;
        }
        state.candidate = Some(target_build.clone());
        let version_dir = self.root.join("versions").join(&target_build.version);
        ensure_directory(&version_dir)?;
        let destination = self.version_dir(target_build);
        self.advance(state, Phase::Extracting)?;
        if destination.try_exists()? {
            if self.native_executable(target_build)?.is_none()
                || !archive.matches_existing(&destination)?
            {
                return Err(invalid(
                    "existing version directory failed release verification",
                ));
            }
            archive.ensure_fresh()?;
            self.advance(state, Phase::VerifyingPayload)?;
        } else {
            let temp = tempfile::Builder::new()
                .prefix(retention::STAGE_PREFIX)
                .tempdir_in(&version_dir)?;
            let payload = temp.path().join("payload");
            fs::create_dir(&payload)?;
            write_atomic(&temp.path().join(retention::STAGE_MARKER), b"v1")?;
            archive.extract(&payload)?;
            self.advance(state, Phase::VerifyingPayload)?;
            write_atomic(&payload.join(MARKER), b"ok")?;
            sync_tree(&payload)?;
            archive.ensure_fresh()?;
            fs::rename(&payload, &destination)?;
            sync_dir(&version_dir)?;
        }
        Ok(())
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn download_directory(&self) -> io::Result<PathBuf> {
        let path = self.updates.join("downloads");
        ensure_directory(&path)?;
        Ok(path)
    }

    pub(crate) fn operation_lock(&self) -> io::Result<ReleaseLock> {
        self.lock("operation.lock")
    }

    pub fn activate_pending(&self) -> io::Result<ActivationOutcome> {
        let _running = self.lock("launcher.lock")?;
        self.activate_locked()
    }

    fn activate_locked(&self) -> io::Result<ActivationOutcome> {
        let operation = self.operation_lock()?;
        let _lock = self.update_lock()?;
        #[cfg(target_os = "linux")]
        linux_installer::cleanup_execution_directories(&self.updates);
        let (mut state, rolled_back) = self.recover_state()?;
        if rolled_back {
            if let Some(installer) = &state.installer {
                self.cleanup_installer(installer.kind);
            }
            return Ok(ActivationOutcome::RolledBack);
        }
        if state.state != Phase::Staged {
            if let Some(installer) = &state.installer {
                self.cleanup_installer(installer.kind);
            }
            if state.state == Phase::Committed {
                self.prune_committed_versions(&state);
            }
            return Ok(ActivationOutcome::Unchanged);
        }
        if let Some(installer) = state.installer.clone() {
            return self.activate_installer(&mut state, installer, &operation);
        }
        let candidate = state
            .candidate
            .clone()
            .ok_or_else(|| invalid("staged build is missing"))?;
        let Some(candidate_executable) = self.native_executable(&candidate)? else {
            state.fail("incomplete_staged_build")?;
            self.save(&state)?;
            return Ok(ActivationOutcome::RolledBack);
        };
        if let Err(error) = archive::check_staged_manifest(
            &self.version_dir(&candidate),
            &candidate,
            state.manifest_required,
        ) {
            state.fail(if archive::is_expired(&error) {
                "release_archive_expired"
            } else {
                "invalid_staged_release_manifest"
            })?;
            self.save(&state)?;
            if archive::is_expired(&error)
                && [self.current()?, self.previous()?]
                    .into_iter()
                    .flatten()
                    .all(|protected| !protected.same_directory(&candidate))
            {
                self.remove_version(&candidate);
            }
            return Ok(ActivationOutcome::RolledBack);
        }
        let (rollback, prior) = self.activation_pointers(&mut state)?;
        let next = VersionPointer::switching(
            candidate.clone(),
            self.staged_build_time(&state),
            rollback.as_ref(),
            state.generation,
        );
        self.advance(&mut state, Phase::WaitingForExit)?;
        self.advance(&mut state, Phase::Installing)?;
        self.record_activation(&state, rollback.as_ref(), prior.as_ref())?;
        self.advance(&mut state, Phase::Switching)?;
        self.write_pointer("previous.json", rollback.as_ref())?;
        self.write_pointer("current.json", Some(&next))?;
        self.advance(&mut state, Phase::HealthChecking)?;
        let probe_started = Instant::now();
        if let Err(error) = health_check(&candidate_executable) {
            self.log_launcher(
                "candidate_health_check_failed",
                serde_json::json!({
                    "kind": format!("{:?}", error.kind()),
                    "os_code": error.raw_os_error(),
                    "elapsed_ms": probe_started.elapsed().as_millis(),
                    "detail": error.to_string(),
                }),
            );
            self.rollback(
                &mut state,
                "candidate_health_check_failed",
                rollback.as_ref(),
                prior.as_ref(),
            )?;
            self.finish_activation(state.generation)?;
            return Ok(ActivationOutcome::RolledBack);
        }
        if let Err(error) = archive::check_staged_manifest(
            &self.version_dir(&candidate),
            &candidate,
            state.manifest_required,
        ) {
            let reason = if archive::is_expired(&error) {
                "release_archive_expired"
            } else {
                "invalid_staged_release_manifest"
            };
            self.log_launcher(reason, serde_json::json!({"detail": error.to_string()}));
            self.rollback(&mut state, reason, rollback.as_ref(), prior.as_ref())?;
            self.finish_activation(state.generation)?;
            return Ok(ActivationOutcome::RolledBack);
        }
        self.commit_activation(&mut state, next)
    }

    fn activation_pointers(
        &self,
        state: &mut Status,
    ) -> io::Result<(Option<VersionPointer>, Option<VersionPointer>)> {
        let current = self.bootable_version_pointer("current.json")?;
        let previous = self.bootable_version_pointer("previous.json")?;
        let rollback = current.or_else(|| previous.clone());
        let prior = previous
            .filter(|pointer| rollback.as_ref().map(|old| &old.build) != Some(&pointer.build));
        state.previous = rollback.as_ref().map(|pointer| pointer.build.clone());
        state.prior_rollback = prior.as_ref().map(|pointer| pointer.build.clone());
        Ok((rollback, prior))
    }

    fn commit_activation(
        &self,
        state: &mut Status,
        mut next: VersionPointer,
    ) -> io::Result<ActivationOutcome> {
        state.confirmed = Some(next.build.clone());
        state.failure_count = 0;
        state.last_failure_reason = None;
        state.transition(Phase::Committed)?;
        next.confirm(state.updated_at)?;
        self.write_pointer("current.json", Some(&next))?;
        self.save(state)?;
        self.finish_activation(state.generation)?;
        self.prune_committed_versions(state);
        Ok(ActivationOutcome::Committed)
    }

    pub fn launch(
        &self,
        args: &[impl AsRef<OsStr>],
        interrupted: impl Fn() -> bool,
    ) -> io::Result<i32> {
        self.launch_with_mode(args, interrupted, false)
    }

    pub fn launch_registered_service(
        &self,
        args: &[impl AsRef<OsStr>],
        interrupted: impl Fn() -> bool,
    ) -> io::Result<i32> {
        self.launch_with_mode(args, interrupted, true)
    }

    fn launch_with_mode(
        &self,
        args: &[impl AsRef<OsStr>],
        interrupted: impl Fn() -> bool,
        registered: bool,
    ) -> io::Result<i32> {
        let _running = self.lock("launcher.lock")?;
        if registered {
            let Some(directory) = self.registered_data_directory()? else {
                return Ok(0);
            };
            let mut launch_directories = args
                .windows(2)
                .filter(|pair| pair[0].as_ref() == "--data-dir")
                .map(|pair| Path::new(pair[1].as_ref()));
            if launch_directories.next() != Some(directory.as_path())
                || launch_directories.next().is_some()
            {
                return Err(invalid(
                    "launcher arguments do not match its service registration",
                ));
            }
        }
        // An ordinary launch applies any staged build, including a restart recorded before a crash.
        let _ = self.take_restart()?;
        loop {
            if interrupted() || self.stop_requested()? {
                return Ok(0);
            }
            self.activate_for_launch()?;
            let Some(status) = self.launch_current(args, &interrupted, registered)? else {
                return Ok(0);
            };
            if interrupted() || self.stop_requested()? {
                return Ok(0);
            }
            if !status.success() || !self.take_restart()? {
                return Ok(exit_code(status));
            }
        }
    }

    fn activate_for_launch(&self) -> io::Result<()> {
        match self.activate_locked() {
            Ok(outcome) => self.log_launcher(
                "activation_checked",
                serde_json::json!({"outcome": format!("{outcome:?}")}),
            ),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                // An updater may prepare a candidate while the current binary keeps serving.
                // Confirm the lock holder has not left a pointer switch pending before using it.
                self.log_launcher(
                    "activation_deferred",
                    serde_json::json!({ "reason": "update_lock_busy", "detail": error.to_string() }),
                );
                if self.activation_unresolved()? {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn launch_current(
        &self,
        args: &[impl AsRef<OsStr>],
        interrupted: &impl Fn() -> bool,
        registered: bool,
    ) -> io::Result<Option<ExitStatus>> {
        let binary = self.resolve(registered)?;
        let installed_key = installation::read_public_key(&self.root)?;
        for attempt in 0..=RESTART_LIMIT {
            if interrupted() || self.stop_requested()? {
                return Ok(None);
            }
            let started = Instant::now();
            let mut command = Command::new(&binary);
            command
                .args(args)
                .env("CODEAGENT_RELEASE_ROOT", &self.root)
                .env("CODEAGENT_RELEASE_LAUNCHER", "1");
            if let Some(key) = &installed_key {
                command.env("CODEAGENT_RELEASE_PUBLIC_KEY", key);
            }
            let status = supervision::wait(command.spawn()?, interrupted)?;
            if interrupted()
                || self.stop_requested()?
                || attempt == RESTART_LIMIT
                || started.elapsed() >= STARTUP_GRACE
                || !crashed(status)
            {
                self.log_launcher(
                    "process_exited",
                    serde_json::json!({ "exit_code": exit_code(status) }),
                );
                return Ok(Some(status));
            }
            self.log_launcher(
                "startup_crash_restart",
                serde_json::json!({
                    "exit_code": exit_code(status), "next_attempt": attempt + 1
                }),
            );
        }
        unreachable!("restart loop returns at its bound")
    }

    fn recover(&self, state: &mut Status) -> io::Result<bool> {
        match state.state {
            Phase::Switching | Phase::HealthChecking => {
                let rollback = state
                    .previous
                    .as_ref()
                    .map(|build| self.pointer_for_build(build));
                let prior = state
                    .prior_rollback
                    .as_ref()
                    .map(|build| self.pointer_for_build(build));
                self.rollback(
                    state,
                    "activation_interrupted",
                    rollback.as_ref(),
                    prior.as_ref(),
                )?;
                Ok(true)
            }
            Phase::Checking
            | Phase::Prechecking
            | Phase::Downloading
            | Phase::VerifyingArtifact
            | Phase::Extracting
            | Phase::VerifyingPayload
            | Phase::WaitingForExit
            | Phase::Installing => {
                state.fail("update_interrupted")?;
                self.save(state)?;
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn rollback(
        &self,
        state: &mut Status,
        reason: &'static str,
        previous: Option<&VersionPointer>,
        prior: Option<&VersionPointer>,
    ) -> io::Result<()> {
        self.write_pointer("current.json", previous)?;
        self.write_pointer("previous.json", prior)?;
        state.confirmed.clone_from(&state.previous);
        state.record_failure(reason);
        self.advance(state, Phase::RolledBack)?;
        if state.installer.is_none()
            && let Some(failed) = &state.candidate
            && [previous, prior]
                .into_iter()
                .flatten()
                .all(|pointer| !pointer.build.same_directory(failed))
        {
            self.remove_version(failed);
        }
        Ok(())
    }

    fn remove_version(&self, build: &Build) {
        if build.validate().is_ok() && matches!(self.native_executable(build), Ok(Some(_))) {
            let directory = self.version_dir(build);
            if let Err(error) = fs::remove_dir_all(directory) {
                agent_telemetry::event!(Warn, "failed to remove obsolete release");
                tracing::warn!(kind = ?error.kind(), "failed to remove obsolete release");
            }
        }
    }

    fn version_dir(&self, build: &Build) -> PathBuf {
        version_dir_at(&self.root, build)
    }

    fn lock(&self, name: &str) -> io::Result<ReleaseLock> {
        let lock = ReleaseLock::exclusive(self.open_lock_file(name)?)?;
        if self.uninstalling()? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "release uninstallation is in progress",
            ));
        }
        Ok(lock)
    }

    fn open_lock_file(&self, name: &str) -> io::Result<File> {
        open_lock_file(&self.updates.join(name))
    }

    fn advance(&self, state: &mut Status, phase: Phase) -> io::Result<()> {
        state.transition(phase)?;
        self.save(state)
    }

    fn save(&self, state: &Status) -> io::Result<()> {
        self.write_journal(state)?;
        self.refresh_legacy_state(state);
        self.log_transition(state);
        Ok(())
    }

    pub(super) fn read_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &Path,
    ) -> io::Result<Option<T>> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => Ok(Some(serde_json::from_slice(&strict_read(
                path,
                METADATA_LIMIT,
            )?)?)),
            Ok(_) => Err(invalid("release metadata is not a regular file")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn version_dir_at(root: &Path, build: &Build) -> PathBuf {
    root.join("versions")
        .join(&build.version)
        .join(&build.commit_id)
}

pub(crate) struct ReleaseLock(File);

impl ReleaseLock {
    fn exclusive(file: File) -> io::Result<Self> {
        file.try_lock().map_err(io::Error::from)?;
        Ok(Self(file))
    }
}

impl Drop for ReleaseLock {
    fn drop(&mut self) {
        // A forked child may briefly retain the same open file description before exec.
        let _ = self.0.unlock();
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => return Err(invalid("invalid release lock file")),
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

pub fn native_target() -> String {
    let os = match std::env::consts::OS {
        "windows" => "pc-windows-msvc",
        "macos" => "apple-darwin",
        "linux" => "unknown-linux-gnu",
        other => other,
    };
    format!("{}-{os}", std::env::consts::ARCH)
}

pub fn native_package_type() -> String {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", _) => "Windows-corefull".into(),
        ("linux", "x86_64") => "Linux_x64".into(),
        ("linux", "aarch64") => "Linux_arm64".into(),
        ("macos", "aarch64") => "macos-arm64".into(),
        ("macos", "x86_64") => "macos-x86_64".into(),
        (os, arch) => format!("{os}-{arch}"),
    }
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => sync_dir(path.parent().unwrap()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.is_dir() {
                Ok(())
            } else {
                Err(invalid("invalid release directory"))
            }
        }
        Err(error) => Err(error),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap();
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    sync_dir(parent)
}

fn sync_tree(path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        }
    }
    sync_dir(path)
}

fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn health_check(path: &Path) -> io::Result<()> {
    let mut command = Command::new(path);
    command.arg("--health-check");
    wait_for_probe(command, "health check")
}

fn wait_for_probe(mut command: Command, purpose: &str) -> io::Result<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(io::Error::other(format!(
                    "release {purpose} exited with {status}"
                )));
            }
            Ok(None) if started.elapsed() < HEALTH_TIMEOUT => {
                thread::sleep(Duration::from_millis(100))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return result.and(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("release {purpose} timed out"),
                )));
            }
        }
    }
}

fn crashed(status: ExitStatus) -> bool {
    #[cfg(windows)]
    return status.code().is_some_and(|code| code < 0);
    #[cfg(not(windows))]
    status.code().is_none()
}

fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
