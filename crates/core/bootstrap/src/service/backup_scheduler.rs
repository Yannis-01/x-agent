//! 每日本机备份和保留策略。

use super::{
    backup_catalog::{
        DATABASE_FILE, MANIFEST_FILE, PREFIX, backup_io_error, date_suffix, invalid_directory,
        is_manual_name, plain_directory, recovery_candidates, verify_backup_bundle,
    },
    backup_status::BackupStatus,
};
use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use codeagent_plugin_configuration_and_feature_flags::Backup;
use codeagent_plugin_session_management::storage::{BackupError, BackupManifest, SqliteStore};
use context_management_contracts::{SnapshotCapture, SnapshotCaptureRequest, SnapshotTrigger};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

use codeagent_plugin_updates_and_operations::backup::scheduler::BackupTaskBackend;
#[cfg(test)]
use {
    super::access::detached_writes::DetachedWrites,
    std::{fs::File, time::Duration},
};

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

    #[cfg(test)]
    pub(super) async fn run(
        self,
        stop: watch::Receiver<bool>,
        instance_lock: Arc<File>,
        writes: DetachedWrites,
    ) {
        codeagent_plugin_updates_and_operations::backup::scheduler::run(
            self,
            stop,
            instance_lock,
            writes,
        )
        .await;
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
        let manifest = codeagent_plugin_updates_and_operations::backup::publish_bundle(
            &self.directory,
            destination,
            |staging| {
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
                    staging.join(DATABASE_FILE),
                    SNAPSHOT_SCHEMA_VERSION,
                    move || stopped(signal.as_ref()) || store.runtime_fault().is_some(),
                )
                .map_err(backup_io_error)?;
                manifest
                    .write_json(staging.join(MANIFEST_FILE))
                    .map_err(io::Error::other)?;
                Ok(manifest)
            },
            || {
                check_shutdown(shutdown.as_ref())?;
                self.check_primary_health()
            },
        )?;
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
        codeagent_plugin_updates_and_operations::backup::retention::prune_daily(
            self,
            oldest_retained_date,
            active,
            manifest,
            recovery_candidates(&self.directory, |name| date_suffix(name).is_some())?,
            move || stopped(shutdown.as_ref()),
        )
    }
}

impl BackupTaskBackend for BackupScheduler {
    fn daily(
        &self,
        already_verified: Option<&str>,
        signal: watch::Receiver<bool>,
        check_prior_backups: bool,
    ) -> io::Result<String> {
        let result = self.run_once_until(None, already_verified, Some(signal.clone()));
        self.report_backup_result(
            codeagent_plugin_session_management::storage::BackupNotice::Daily,
            &result,
        );
        let has_recoverable_full = self.status.completed_at().is_some();
        if (check_prior_backups || !has_recoverable_full) && !stopped(Some(&signal)) {
            let cancelled = move || stopped(Some(&signal));
            if !has_recoverable_full {
                self.status.verify_previous(&self.directory, cancelled);
            } else if result.is_ok() {
                self.status
                    .verify_candidates(&self.directory, is_manual_name, cancelled);
            }
        }
        result
    }

    fn wal(&self, signal: watch::Receiver<bool>) -> io::Result<()> {
        let result = self.capture_wal(Some(signal), true);
        self.report_backup_result(
            codeagent_plugin_session_management::storage::BackupNotice::Continuous,
            &result,
        );
        result
    }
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
