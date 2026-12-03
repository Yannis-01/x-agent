//! 每日本机备份和保留策略。

use super::{
    access::detached_writes::DetachedWrites,
    backup_catalog::{
        DATABASE_FILE, LEGACY_WAL_FILE, LEGACY_WAL_MANIFEST_FILE, MANIFEST_FILE, PREFIX,
        backup_io_error, date_suffix, invalid_directory, is_manual_name, plain_directory,
        recovery_candidates, verify_backup_bundle,
    },
    backup_status::BackupStatus,
};
use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use codeagent_plugin_configuration_and_feature_flags::Backup;
use codeagent_plugin_session_management::storage::{BackupError, BackupManifest, SqliteStore};
use context_management_contracts::{SnapshotCapture, SnapshotCaptureRequest, SnapshotTrigger};
use std::{
    fs,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::MissedTickBehavior};

const CHECK_INTERVAL: Duration = Duration::from_secs(60);
const WAL_INTERVAL: Duration = Duration::from_secs(5);

mod continuous;
mod retention;

#[derive(Clone)]
pub(super) struct BackupScheduler {
    store: SqliteStore,
    snapshots: Arc<dyn SnapshotCapture>,
    database_path: PathBuf,
    directory: PathBuf,
    profile: Backup,
    status: BackupStatus,
    operation: Arc<Mutex<()>>,
    wal: Arc<Mutex<continuous::WalCaptureState>>,
}

impl BackupScheduler {
    pub(super) fn retention_days(&self) -> u32 {
        self.profile.retention_days
    }

    pub(super) fn new(
        store: SqliteStore,
        snapshots: Arc<dyn SnapshotCapture>,
        database_path: PathBuf,
        directory: PathBuf,
        profile: Backup,
        status: BackupStatus,
    ) -> Self {
        Self {
            store,
            snapshots,
            database_path,
            directory,
            profile,
            status,
            operation: Arc::new(Mutex::new(())),
            wal: Arc::default(),
        }
    }

    /// 首次检查立即发起，后续读取本机日历，跳过服务未运行期间的中间日期。
    pub(super) async fn run(
        self,
        mut stop: watch::Receiver<bool>,
        instance_lock: Arc<File>,
        writes: DetachedWrites,
    ) {
        let mut checks = tokio::time::interval(CHECK_INTERVAL);
        checks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut wal_checks = tokio::time::interval(WAL_INTERVAL);
        wal_checks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut already_verified: Option<String> = None;
        let mut first_check = true;
        while !*stop.borrow() {
            tokio::select! {
                biased;
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        break;
                    }
                }
                _ = checks.tick() => {
                    let Some(permit) = writes.wait_admit(&mut stop).await else {
                        break;
                    };
                    let scheduler = self.clone();
                    let previous = already_verified.clone();
                    let signal = stop.clone();
                    let backup_lock = instance_lock.clone();
                    let check_prior_backups = std::mem::take(&mut first_check);
                    match tokio::task::spawn_blocking(move || {
                        // 阻塞批次可能在调度任务取消后继续写盘，实例锁和维护许可随批次释放。
                        let _guard = backup_lock;
                        let _permit = permit;
                        let result = scheduler.run_once_until(None, previous.as_deref(), Some(signal.clone()));
                        scheduler.report_backup_result(codeagent_plugin_session_management::storage::BackupNotice::Daily, &result);
                        let has_recoverable_full = scheduler.status.completed_at().is_some();
                        if (check_prior_backups || !has_recoverable_full) && !stopped(Some(&signal)) {
                            let cancelled = move || stopped(Some(&signal));
                            if !has_recoverable_full {
                                // 当日镜像失效或删除护栏变化时，查找其他安全的全量镜像。
                                scheduler.status.verify_previous(&scheduler.directory, cancelled);
                            } else if result.is_ok() {
                                scheduler.status.verify_candidates(&scheduler.directory, is_manual_name, cancelled);
                            }
                        }
                        result
                    }).await {
                        Ok(Ok(date)) => already_verified = Some(date),
                        Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted && stopped(Some(&stop)) => break,
                        Ok(Err(error)) => tracing::warn!(%error, "daily SQLite backup check failed"),
                        Err(error) => tracing::warn!(%error, "daily SQLite backup task failed"),
                    }
                }
                _ = wal_checks.tick() => {
                    let Some(permit) = writes.wait_admit(&mut stop).await else {
                        break;
                    };
                    let scheduler = self.clone();
                    let signal = stop.clone();
                    let backup_lock = instance_lock.clone();
                    match tokio::task::spawn_blocking(move || {
                        let _guard = backup_lock;
                        let _permit = permit;
                        let result = scheduler.capture_wal(Some(signal), true);
                        scheduler.report_backup_result(codeagent_plugin_session_management::storage::BackupNotice::Continuous, &result);
                        result
                    }).await {
                        Ok(Ok(())) => (),
                        Ok(Err(error)) if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => (),
                        Ok(Err(error)) => tracing::warn!(kind = ?error.kind(), "continuous WAL capture failed; previous archive retained"),
                        Err(error) => tracing::warn!(%error, "continuous WAL capture task failed"),
                    }
                }
            }
        }
    }

    fn report_backup_result<T>(
        &self,
        source: codeagent_plugin_session_management::storage::BackupNotice,
        result: &io::Result<T>,
    ) {
        if result.as_ref().is_err_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            )
        }) {
            return;
        }
        if let Err(error) = self.store.record_backup_notice(source, result.is_err()) {
            tracing::warn!(%error, "could not commit backup notification");
        }
    }

    #[cfg(test)]
    fn run_once(
        &self,
        local_now: Option<&str>,
        already_verified: Option<&str>,
    ) -> io::Result<String> {
        self.run_once_until(local_now, already_verified, None)
    }

    fn run_once_until(
        &self,
        local_now: Option<&str>,
        already_verified: Option<&str>,
        shutdown: Option<watch::Receiver<bool>>,
    ) -> io::Result<String> {
        let _operation = self.operation.try_lock().map_err(|_| busy_error())?;
        check_shutdown(shutdown.as_ref())?;
        self.check_primary_health()?;
        let window = self
            .store
            .local_backup_window(
                &self.profile.local_time,
                self.profile.retention_days,
                local_now,
            )
            .map_err(io::Error::other)?;
        if already_verified == Some(window.latest_due_date.as_str()) {
            return Ok(window.latest_due_date);
        }
        fs::create_dir_all(&self.directory)?;
        if !plain_directory(&self.directory)? {
            return Err(invalid_directory());
        }
        let due = self
            .directory
            .join(format!("{PREFIX}{}", window.latest_due_date));
        let manifest = match fs::symlink_metadata(&due) {
            Ok(metadata) if metadata.is_dir() => {
                // 重启时完整校验已有日期，避免较新的损坏文件淘汰可用旧备份。
                let signal = shutdown.clone();
                verify_backup_bundle(&due, move || stopped(signal.as_ref()))?
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "daily backup destination is occupied",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.capture(&window.latest_due_date, &due, shutdown.clone())?
            }
            Err(error) => return Err(error),
        };
        if self.status.recovery_eligible(&manifest) {
            self.check_primary_health()?;
            let pruning =
                self.prune_before(&window.oldest_retained_date, &due, &manifest, shutdown);
            self.status.record(manifest);
            pruning?;
        }
        Ok(window.latest_due_date)
    }

    pub(super) fn manual_backup(
        &self,
        id: &str,
        request_id: &str,
        token_digest: &str,
        confirm_new: impl FnOnce() -> bool,
        signal: watch::Receiver<bool>,
    ) -> Result<BackupManifest, super::manual_backup::ManualError> {
        use super::manual_backup::ManualError;
        let _operation = self.operation.try_lock().map_err(|_| ManualError::Busy)?;
        check_shutdown(Some(&signal))?;
        if !self
            .store
            .record_manual_backup_confirmation(id, request_id, token_digest, confirm_new)
            .map_err(ManualError::from_storage)?
        {
            return Err(ManualError::Confirmation);
        }
        fs::create_dir_all(&self.directory)?;
        if !plain_directory(&self.directory)? {
            return Err(invalid_directory().into());
        }
        let destination = self.directory.join(id);
        let manifest = match fs::symlink_metadata(&destination) {
            Ok(_) => verify_backup_bundle(&destination, move || stopped(Some(&signal)))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // 之前已发出的完成回执不会因文件丢失而改指一份新镜像。
                if self
                    .store
                    .has_manual_backup_publication(id)
                    .map_err(ManualError::from_storage)?
                {
                    return Err(ManualError::Conflict);
                }
                self.capture(id, &destination, Some(signal))?
            }
            Err(error) => return Err(error.into()),
        };
        if self
            .store
            .record_manual_backup_publication(id, &manifest.sha256)
            .map_err(ManualError::from_storage)?
        {
            self.status.record(manifest.clone());
        }
        Ok(manifest)
    }

    fn capture(
        &self,
        date: &str,
        destination: &Path,
        shutdown: Option<watch::Receiver<bool>>,
    ) -> io::Result<BackupManifest> {
        self.check_primary_health()?;
        let staging = tempfile::tempdir_in(&self.directory)?;
        let now = self
            .store
            .current_utc_timestamp()
            .map_err(io::Error::other)?;
        for session in self.store.list_session_ids().map_err(io::Error::other)? {
            check_shutdown(shutdown.as_ref())?;
            let head = self
                .store
                .event_head(&session)
                .map_err(io::Error::other)?
                .unwrap_or_default();
            let snapshot_id = format!("backup:{date}:{session}:{head}");
            // 先由当前可信快照服务提交捕获，再生成一致的 SQLite 备份镜像。
            self.snapshots
                .capture(SnapshotCaptureRequest {
                    session_id: &session,
                    snapshot_id: &snapshot_id,
                    schema_version: SNAPSHOT_SCHEMA_VERSION,
                    trigger: SnapshotTrigger::Backup,
                    created_at: &now,
                })
                .map_err(io::Error::other)?;
        }
        // 镜像复制使用独立读连接，备份长读不长期占用应用写连接。
        let signal = shutdown.clone();
        let store = self.store.clone();
        let manifest = SqliteStore::create_recoverable_file_backup(
            &self.database_path,
            staging.path().join(DATABASE_FILE),
            SNAPSHOT_SCHEMA_VERSION,
            move || stopped(signal.as_ref()) || store.runtime_fault().is_some(),
        )
        .map_err(backup_io_error)?;
        manifest
            .write_json(staging.path().join(MANIFEST_FILE))
            .map_err(io::Error::other)?;
        // 完成清单和镜像后一次公布；突然停机留下的暂存目录不会参与日期去重。
        check_shutdown(shutdown.as_ref())?;
        self.check_primary_health()?;
        match fs::symlink_metadata(destination) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "daily backup destination is occupied",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        fs::rename(staging.path(), destination)?;
        tracing::info!(backup_id = %date, "SQLite backup captured");
        Ok(manifest)
    }

    fn check_primary_health(&self) -> io::Result<()> {
        if self.store.runtime_fault().is_some() {
            return Err(backup_io_error(
                codeagent_plugin_session_management::storage::BackupError::Cancelled,
            ));
        }
        Ok(())
    }

    fn prune_before(
        &self,
        oldest_retained_date: &str,
        active: &Path,
        manifest: &BackupManifest,
        shutdown: Option<watch::Receiver<bool>>,
    ) -> io::Result<()> {
        let candidates = recovery_candidates(&self.directory, |name| date_suffix(name).is_some())?;
        let expired =
            |name: &str| date_suffix(name).is_some_and(|date| date < oldest_retained_date);
        if !candidates.iter().any(|(name, _, _)| expired(name)) {
            return Ok(());
        }
        let signal = shutdown.clone();
        let retained = self.retain_verified_history(
            manifest,
            candidates
                .iter()
                .filter(|(_, path, _)| path != active)
                .map(|(_, path, manifest)| (path.as_path(), manifest)),
            move || stopped(signal.as_ref()),
        )?;
        for (name, directory, _) in candidates {
            check_shutdown(shutdown.as_ref())?;
            if expired(&name) && retained.as_ref().is_none_or(|(path, _)| *path != directory) {
                let Some(result) = self.status.with_retention_permit(
                    manifest,
                    retained.as_ref().map(|(_, manifest)| manifest),
                    || remove_daily_backup(&directory),
                ) else {
                    break;
                };
                result?;
            }
        }
        Ok(())
    }
}

fn remove_daily_backup(directory: &Path) -> io::Result<()> {
    // 先清理可选旧附件，删除失败时仍保留可独立恢复的镜像和清单。
    for name in [LEGACY_WAL_FILE, LEGACY_WAL_MANIFEST_FILE] {
        match fs::remove_file(directory.join(name)) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    fs::remove_file(directory.join(DATABASE_FILE))?;
    fs::remove_file(directory.join(MANIFEST_FILE))?;
    fs::remove_dir(directory)
}

fn busy_error() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "another backup is in progress")
}

fn stopped(shutdown: Option<&watch::Receiver<bool>>) -> bool {
    shutdown.is_some_and(|signal| *signal.borrow() || signal.has_changed().is_err())
}

fn check_shutdown(shutdown: Option<&watch::Receiver<bool>>) -> io::Result<()> {
    if stopped(shutdown) {
        return Err(backup_io_error(BackupError::Cancelled));
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/service/backup_scheduler/tests/recovery_drill.rs"]
mod recovery_drill;
#[cfg(test)]
#[path = "../../tests/unit/service/backup_scheduler/tests.rs"]
mod tests;
