//! Admission, temporary downloads and the isolated native updater process.

use super::{
    backend::ReleaseBackend,
    download::{DownloadedFormat, DownloadedRelease, RemoteRelease, destination_path},
    policy::valid_forced_identity,
    same_commit,
};
#[cfg(any(windows, target_os = "linux"))]
use crate::release_install::InstallerTask;
use crate::release_install::{
    ArchiveFormat, Phase, ReleaseInstall, ReleaseLock, ReleaseSelection, Status, UpdateTask,
};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use tokio::{
    process::Command,
    sync::{Mutex, watch},
};
use updates_and_operations_contracts::updates::{
    DownloadReceipt, InstallResult, ReleasePackage, UpdateError,
};

#[cfg(test)]
#[path = "../../tests/unit/releases/online/tests.rs"]
mod tests;

const PREPARE_TIMEOUT: Duration = Duration::from_secs(600);
const DOWNLOAD_TTL: Duration = Duration::from_secs(600);

#[derive(Clone)]
pub struct OnlineUpdateConfig {
    pub root: PathBuf,
    pub public_key: [u8; 32],
    /// Release distributions install the updater in the stable bin directory.
    /// Core provides the isolated task worker for Unix tar.zst releases and when the separate updater is absent.
    pub updater: Option<PathBuf>,
    pub launcher_managed: bool,
    pub initial_delay: Duration,
    pub interval: Option<Duration>,
}

pub(super) struct OnlineUpdates {
    pub install: ReleaseInstall,
    pub initial_delay: Duration,
    pub interval: Option<Duration>,
    directory: PathBuf,
    public_key: [u8; 32],
    updater: Option<PathBuf>,
    launcher_managed: bool,
    pending: Mutex<Option<PendingDownload>>,
    authority: Mutex<PreparationAuthority>,
}

struct PendingDownload {
    artifact: DownloadedRelease,
    offer: ReleasePackage,
    profile_revision: u64,
    expires: Instant,
}

#[derive(Default)]
struct PreparationAuthority {
    forced: Option<ReleasePackage>,
    last_forced: Option<ReleasePackage>,
    withdrawn: Option<ReleasePackage>,
    profile_revision: Option<u64>,
    active: Option<ActivePreparation>,
}

impl PreparationAuthority {
    fn permits(&self, selected: &ReleasePackage) -> bool {
        self.forced
            .as_ref()
            .is_none_or(|forced| same_directed_build(forced, selected))
    }

    fn check(
        &self,
        operation: &Arc<ReleaseLock>,
        selected: &ReleasePackage,
    ) -> Result<(), UpdateError> {
        let revoked = self.active.as_ref().is_some_and(|active| {
            active.operation.ptr_eq(&Arc::downgrade(operation))
                && active.selected == *selected
                && *active.superseded.borrow()
        });
        if revoked || !self.permits(selected) {
            return Err(UpdateError::OfferChanged);
        }
        Ok(())
    }
}

struct ActivePreparation {
    operation: Weak<ReleaseLock>,
    selected: ReleasePackage,
    profile_revision: u64,
    forced: bool,
    generation: u64,
    superseded: watch::Sender<bool>,
}

pub(super) struct PrepareAttempt {
    generation: u64,
    superseded: watch::Receiver<bool>,
}

impl PrepareAttempt {
    pub(super) async fn superseded(&mut self) {
        let _ = self.superseded.wait_for(|superseded| *superseded).await;
    }
}

fn same_directed_build(forced: &ReleasePackage, selected: &ReleasePackage) -> bool {
    if forced.version != selected.version
        || forced.sha256.as_deref().is_some_and(|digest| {
            !selected
                .sha256
                .as_deref()
                .is_some_and(|selected| selected.eq_ignore_ascii_case(digest))
        })
    {
        return false;
    }
    match forced.commit_id.as_deref() {
        Some(commit) => selected
            .commit_id
            .as_deref()
            .is_some_and(|selected| same_commit(commit, selected)),
        None => forced.sha256.is_some() || forced.download_url == selected.download_url,
    }
}

impl OnlineUpdates {
    pub fn new(config: &OnlineUpdateConfig) -> io::Result<Self> {
        if !config.root.is_absolute()
            || config
                .updater
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "release root and updater paths must be absolute",
            ));
        }
        ed25519_dalek::VerifyingKey::from_bytes(&config.public_key)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let install = ReleaseInstall::open(&config.root)?;
        let directory = install.download_directory()?;
        Ok(Self {
            install,
            directory,
            public_key: config.public_key,
            updater: config.updater.clone(),
            launcher_managed: config.launcher_managed,
            initial_delay: config.initial_delay,
            interval: config.interval.filter(|interval| !interval.is_zero()),
            pending: Mutex::new(None),
            authority: Mutex::default(),
        })
    }

    pub(super) fn admit(&self) -> Result<Arc<ReleaseLock>, UpdateError> {
        self.install
            .operation_lock()
            .map(Arc::new)
            .map_err(|error| match error.kind() {
                io::ErrorKind::WouldBlock => UpdateError::StateConflict,
                _ => stage_error(error),
            })
    }

    pub(super) fn status(&self) -> Result<Status, UpdateError> {
        self.install.status().map_err(stage_error)
    }

    pub(super) async fn observe_force(
        &self,
        forced: Option<&ReleasePackage>,
        revoked: bool,
        held: Option<&Arc<ReleaseLock>>,
    ) -> Result<(), UpdateError> {
        let forced = forced.filter(|package| valid_forced_identity(package));
        let mut authority = self.authority.lock().await;
        if let Some(package) = forced {
            authority.last_forced = Some(package.clone());
            authority.withdrawn = None;
        }
        authority.forced = forced.cloned();
        if revoked && forced.is_none() {
            authority.withdrawn = authority.last_forced.clone();
            if let Some(active) = authority.active.take_if(|active| active.forced)
                && let Err(error) = self.withdraw_active(held, &active).await
            {
                // 磁盘代次尚未撤回。保留记录和代次，下一次查新可以重试。
                authority.active = Some(active);
                return Err(error);
            }
            return Ok(());
        }
        if let Some(active) = &authority.active
            && !authority.permits(&active.selected)
            && let Some(operation) = held.map(Arc::clone).or_else(|| active.operation.upgrade())
        {
            // Keep the operation admitted until the child releases its update lock and
            // the journal is fenced. An independent launcher cannot activate in between.
            active.superseded.send_replace(true);
            self.withdraw(&operation, active.generation).await?;
        }
        Ok(())
    }

    pub(super) async fn latest_forced(&self) -> Option<ReleasePackage> {
        self.authority.lock().await.forced.clone()
    }

    pub(super) async fn retire_profile(
        &self,
        profile_revision: u64,
        held: Option<&Arc<ReleaseLock>>,
    ) -> Result<(), UpdateError> {
        let mut authority = self.authority.lock().await;
        if authority.profile_revision != Some(profile_revision) {
            return Ok(());
        }
        let active = authority
            .active
            .take_if(|active| active.profile_revision == profile_revision);
        if let Some(active) = active
            && let Err(error) = self.withdraw_active(held, &active).await
        {
            // 磁盘代次尚未撤回。保留记录和账号归属，下一次查新可以重试。
            authority.active = Some(active);
            return Err(error);
        }
        authority.forced = None;
        authority.profile_revision = None;
        Ok(())
    }

    /// 撤回已登记的准备代次。优先复用调用方本轮已持有的操作锁，其次是准备登记的锁；
    /// 两者都没有时才重新加锁，此时若有其他操作正在运行则返回冲突。
    async fn withdraw_active(
        &self,
        held: Option<&Arc<ReleaseLock>>,
        active: &ActivePreparation,
    ) -> Result<(), UpdateError> {
        let operation = match held {
            Some(operation) => Arc::clone(operation),
            None => match active.operation.upgrade() {
                Some(operation) => operation,
                None => self.admit()?,
            },
        };
        active.superseded.send_replace(true);
        self.withdraw(&operation, active.generation).await
    }

    pub(super) async fn observe_profile(&self, profile_revision: u64) {
        self.authority.lock().await.profile_revision = Some(profile_revision);
    }

    pub(super) async fn ensure_current(
        &self,
        operation: &Arc<ReleaseLock>,
        selected: &ReleasePackage,
    ) -> Result<(), UpdateError> {
        self.authority.lock().await.check(operation, selected)
    }

    async fn withdraw(&self, operation: &ReleaseLock, generation: u64) -> Result<(), UpdateError> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match self.install.supersede_online_attempt(operation, generation) {
                    Ok(()) => return Ok(()),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    Err(error) => return Err(stage_error(error)),
                }
            }
        })
        .await
        .map_err(|_| UpdateError::StateConflict)?
    }

    pub(super) fn reconcile_forced_stage(
        &self,
        package: &ReleasePackage,
        state: &Status,
        operation: Option<&ReleaseLock>,
    ) -> Result<Option<String>, UpdateError> {
        let staged = state.staged_version().map(str::to_owned);
        let Ok(target) = ReleaseSelection::new(package.version.clone(), package.commit_id.clone())
        else {
            return Ok(staged);
        };
        let digest = package.sha256.as_deref();
        if staged.is_none() || state.staged_matches(&target, digest) {
            return Ok(staged);
        }
        let acquired;
        let operation = match operation {
            Some(operation) => operation,
            None => {
                acquired = self.admit()?;
                &acquired
            }
        };
        self.install
            .reconcile_forced_stage(operation, &target, digest)
            .map_err(|error| match error.kind() {
                io::ErrorKind::WouldBlock => UpdateError::StateConflict,
                _ => stage_error(error),
            })
    }

    pub(super) async fn fetch(
        &self,
        backend: &ReleaseBackend,
        package: ReleasePackage,
        sha256: Option<&str>,
        destination: Option<&str>,
        progress: impl Fn(u64, Option<u64>),
    ) -> Result<DownloadedRelease, UpdateError> {
        let destination = destination_path(&self.directory, destination)?;
        let mut pending = self.pending.lock().await;
        if pending
            .as_ref()
            .is_some_and(|value| value.expires <= Instant::now())
        {
            pending.take();
        }
        drop(pending);
        RemoteRelease::new(package, sha256)?
            .fetch(
                backend,
                &self.directory,
                destination,
                &self.public_key,
                progress,
            )
            .await
    }

    pub(super) async fn publish(
        &self,
        artifact: DownloadedRelease,
        offer: ReleasePackage,
        profile_revision: u64,
    ) -> Result<DownloadReceipt, UpdateError> {
        let local_path = artifact
            .path
            .to_str()
            .ok_or(UpdateError::StageFailed)?
            .to_owned();
        self.pending.lock().await.replace(PendingDownload {
            artifact,
            offer,
            profile_revision,
            expires: Instant::now() + DOWNLOAD_TTL,
        });
        Ok(DownloadReceipt { local_path })
    }

    pub(super) async fn take(
        &self,
        local_path: &str,
        selected: &ReleasePackage,
        profile_revision: u64,
    ) -> Result<DownloadedRelease, UpdateError> {
        let mut pending = self.pending.lock().await;
        if pending
            .as_ref()
            .is_some_and(|value| value.expires <= Instant::now())
        {
            return Err(UpdateError::InvalidRequest);
        }
        let download = pending.as_ref().ok_or(UpdateError::InvalidRequest)?;
        if download.profile_revision != profile_revision {
            *pending = None;
            return Err(UpdateError::OfferChanged);
        }
        if download.artifact.path.to_str() != Some(local_path)
            || download.offer.version != selected.version
            || download.offer.commit_id != selected.commit_id
            || download.offer.download_url != selected.download_url
            || download.offer.signature_url != selected.signature_url
            || selected.sha256.as_deref().is_some_and(|digest| {
                !hex::encode(download.artifact.digest).eq_ignore_ascii_case(digest)
            })
        {
            return Err(UpdateError::InvalidRequest);
        }
        Ok(pending.take().unwrap().artifact)
    }

    pub(super) async fn stage(
        &self,
        artifact: DownloadedRelease,
        attempt: &mut PrepareAttempt,
    ) -> Result<InstallResult, UpdateError> {
        if *attempt.superseded.borrow() {
            return Err(UpdateError::OfferChanged);
        }
        let generation = attempt.generation;
        let mut file = tempfile::Builder::new()
            .prefix("task-")
            .suffix(".json")
            .tempfile_in(&self.directory)
            .map_err(stage_error)?;
        let target = artifact.selection;
        let use_stable_updater = match artifact.format {
            DownloadedFormat::Archive(format, signature) => {
                let task = UpdateTask {
                    generation,
                    local_path: artifact.path.to_path_buf(),
                    signature: hex::encode(signature),
                    public_key: hex::encode(self.public_key),
                    sha256: hex::encode(artifact.digest),
                    target: target.clone(),
                };
                serde_json::to_writer(file.as_file_mut(), &task)
                    .map_err(|_| UpdateError::StageFailed)?;
                format == ArchiveFormat::Zip
            }
            #[cfg(any(windows, target_os = "linux"))]
            DownloadedFormat::Installer {
                kind,
                build_time,
                signature,
            } => {
                let task = InstallerTask {
                    kind,
                    generation,
                    local_path: artifact.path.to_path_buf(),
                    sha256: hex::encode(artifact.digest),
                    target: target.clone(),
                    build_time,
                    signature: signature.map(hex::encode),
                };
                serde_json::to_writer(file.as_file_mut(), &task)
                    .map_err(|_| UpdateError::StageFailed)?;
                false
            }
        };
        file.flush().map_err(stage_error)?;
        let task_file = file.into_temp_path();
        let mut command = self
            .command(&task_file, use_stable_updater)
            .map_err(stage_error)?;
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(stage_error)?;

        let status = tokio::select! {
            biased;
            () = attempt.superseded() => {
                let _ = child.kill().await;
                return Err(UpdateError::OfferChanged);
            }
            result = tokio::time::timeout(PREPARE_TIMEOUT, child.wait()) => match result {
                Ok(result) => result.map_err(stage_error)?,
                Err(_) => {
                    let _ = child.kill().await;
                    return Err(UpdateError::Timeout);
                }
            }
        };
        let activated = match status.code() {
            Some(0) => false,
            Some(3) => true,
            Some(4) => return Err(UpdateError::VerifyFailed),
            Some(5) => return Err(UpdateError::StateConflict),
            Some(6) => return Err(UpdateError::AccessDenied),
            _ => return Err(UpdateError::StageFailed),
        };
        let state = self.status()?;
        if state.generation != generation {
            return Err(UpdateError::StateConflict);
        }
        let installed = match (activated, state.state) {
            (false, Phase::Staged) => state.candidate.as_ref(),
            (true, Phase::Idle) => state.confirmed.as_ref(),
            _ => None,
        }
        .filter(|build| target.matches(build))
        .map(|build| build.version.as_str());
        #[cfg(any(windows, target_os = "linux"))]
        let installed = installed.or_else(|| {
            (!activated && state.staged_installer_matches(&target))
                .then_some(target.candidate_version.as_str())
        });
        let installed = installed.ok_or(UpdateError::StageFailed)?;
        Ok(InstallResult {
            installed_version: installed.to_owned(),
            previous_version: state.confirmed.map(|build| build.version),
            activated,
            should_exit: false,
        })
    }

    pub(super) fn accepted_build(
        &self,
        package: &ReleasePackage,
    ) -> Result<Option<InstallResult>, UpdateError> {
        let target = ReleaseSelection::new(package.version.clone(), package.commit_id.clone())
            .map_err(|_| UpdateError::UnsupportedPackage)?;
        let state = self.status()?;
        if let Some(staged) = Self::staged_receipt(&state) {
            if !state.staged_matches(&target, package.sha256.as_deref()) {
                return Err(UpdateError::StateConflict);
            }
            return Ok(Some(staged));
        }
        let Some(commit) = target.candidate_commit_id.as_deref() else {
            return Ok(None);
        };
        let current = self.install.bootable_current().map_err(stage_error)?;
        Ok(current
            .filter(|build| {
                build.version == target.candidate_version && same_commit(commit, &build.commit_id)
            })
            .map(|build| InstallResult {
                installed_version: build.version.clone(),
                previous_version: Some(build.version),
                activated: true,
                should_exit: false,
            }))
    }

    pub(super) fn staged_receipt(state: &Status) -> Option<InstallResult> {
        let version = state.staged_version()?;
        Some(InstallResult {
            installed_version: version.to_owned(),
            previous_version: state.confirmed.as_ref().map(|build| build.version.clone()),
            activated: false,
            should_exit: false,
        })
    }

    pub(super) async fn request_restart(
        &self,
        operation: &Arc<ReleaseLock>,
        selected: &ReleasePackage,
        profile_revision: u64,
        forced: bool,
        mut receipt: InstallResult,
    ) -> Result<InstallResult, UpdateError> {
        let authority = self.authority.lock().await;
        authority.check(operation, selected)?;
        if authority.profile_revision != Some(profile_revision) {
            return Err(UpdateError::OfferChanged);
        }
        if forced
            && authority.withdrawn.as_ref().is_some_and(|withdrawn| {
                withdrawn.version == selected.version
                    && withdrawn
                        .commit_id
                        .as_deref()
                        .zip(selected.commit_id.as_deref())
                        .is_none_or(|(expected, actual)| same_commit(expected, actual))
            })
        {
            return Err(UpdateError::OfferChanged);
        }
        if receipt.activated {
            return Ok(receipt);
        }
        if let Some(active) = &authority.active
            && (active.profile_revision != profile_revision || *active.superseded.borrow())
        {
            return Err(UpdateError::OfferChanged);
        }
        if !receipt.activated && self.launcher_managed {
            receipt.should_exit = self.install.request_restart().map_err(stage_error)?;
        }
        Ok(receipt)
    }

    pub(super) async fn begin(
        &self,
        operation: &Arc<ReleaseLock>,
        selected: &ReleasePackage,
        profile_revision: u64,
        forced: bool,
    ) -> Result<PrepareAttempt, UpdateError> {
        let mut authority = self.authority.lock().await;
        authority.check(operation, selected)?;
        let generation =
            self.install
                .begin_online_prepare()
                .map_err(|error| match error.kind() {
                    io::ErrorKind::WouldBlock | io::ErrorKind::AlreadyExists => {
                        UpdateError::StateConflict
                    }
                    _ => stage_error(error),
                })?;
        let (superseded, receiver) = watch::channel(false);
        authority.active = Some(ActivePreparation {
            operation: Arc::downgrade(operation),
            selected: selected.clone(),
            profile_revision,
            forced,
            generation,
            superseded,
        });
        Ok(PrepareAttempt {
            generation,
            superseded: receiver,
        })
    }

    pub(super) async fn finish(
        &self,
        operation: &ReleaseLock,
        attempt: PrepareAttempt,
        result: Result<InstallResult, UpdateError>,
    ) -> Result<InstallResult, UpdateError> {
        let _authority = self.authority.lock().await;
        let generation = attempt.generation;
        if *attempt.superseded.borrow() {
            self.withdraw(operation, generation).await?;
            return Err(UpdateError::OfferChanged);
        }
        if let Err(error) = result
            && let Err(storage) = self.install.fail_online_prepare(generation, error.code())
        {
            agent_telemetry::event!(Warn, "could not persist update outcome");
            tracing::warn!(target: "codeagent_updates", kind = ?storage.kind(), "could not persist update outcome");
        }
        result
    }

    fn command(&self, task: &Path, use_stable_updater: bool) -> io::Result<Command> {
        // The stable updater can predate newer artifact formats after a ZIP upgrade.
        if use_stable_updater && let Some(updater) = &self.updater {
            let mut command = Command::new(updater);
            command
                .arg("prepare")
                .arg("--root")
                .arg(self.install.root())
                .arg("--task")
                .arg(task);
            Ok(command)
        } else {
            let mut command = Command::new(std::env::current_exe()?);
            command
                .arg("--prepare-update-task")
                .arg(self.install.root())
                .arg(task);
            Ok(command)
        }
    }
}

fn stage_error(error: io::Error) -> UpdateError {
    match error.kind() {
        io::ErrorKind::PermissionDenied => UpdateError::AccessDenied,
        _ => UpdateError::StageFailed,
    }
}
