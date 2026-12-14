//! 周期采集 WAL，并在最终快照提交后归档剩余帧。

use super::{
    BackupScheduler, SNAPSHOT_SCHEMA_VERSION, backup_io_error, busy_error, stopped,
    verify_backup_bundle,
};
use crate::service::backup_catalog::continuous;
use codeagent_plugin_session_management::storage::{
    BackupError, BackupManifest, WalCaptureRecord, WalGeneration,
};
use std::{
    io,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tempfile::TempDir;
use tokio::sync::watch;

const CAPTURE_BUDGET: Duration = Duration::from_secs(15);
const HISTORY_RETRY_INTERVAL: Duration = Duration::from_secs(60);
const HISTORY_CHECK_INTERVAL: Duration = Duration::from_secs(86_400);

type Extension = (Option<(WalGeneration, TempDir)>, Option<WalCaptureRecord>);

#[derive(Default)]
pub(super) struct WalCaptureState {
    pub(super) generation: Option<WalGeneration>,
    pub(super) next_history_check: Option<Instant>,
}

#[derive(PartialEq, Eq)]
pub(super) enum Publication {
    CurrentGeneration,
    NewGeneration,
    CoverageGap,
}

impl BackupScheduler {
    /// 服务已经停止接纳写请求，且所有任务与最终快照均已完成。
    pub(in crate::service) fn finish_wal_capture(&self) -> io::Result<()> {
        match self.capture_wal(None, false) {
            Err(error)
                if error
                    .get_ref()
                    .and_then(|cause| cause.downcast_ref::<BackupError>())
                    .is_some_and(|cause| matches!(cause, BackupError::IsolatedSessionEvents)) =>
            {
                // 只保留此前已验证的恢复点，等待修复后再推进覆盖。正常停机仍可完成。
                tracing::warn!(
                    reason = "isolated_session_events",
                    "final WAL archive deferred"
                );
                Ok(())
            }
            result => result,
        }
    }

    pub(super) fn capture_wal(
        &self,
        stop: Option<watch::Receiver<bool>>,
        rotate: bool,
    ) -> io::Result<()> {
        let _operation = self.operation.try_lock().map_err(|_| busy_error())?;
        let mut wal = self.wal.lock().map_err(|_| busy_error())?;
        let deadline = Instant::now() + CAPTURE_BUDGET;
        let store = self.store.clone();
        let cancelled = move || {
            stopped(stop.as_ref()) || store.runtime_fault().is_some() || Instant::now() >= deadline
        };
        let extension = match wal.generation.as_mut() {
            None => self
                .begin_generation(cancelled.clone(), None)
                .map(|next| (Some(next), None)),
            Some(active) if rotate && active.should_rotate() => {
                let directory = continuous::create_generation(&self.directory)?;
                active
                    .rotate(
                        &self.store,
                        directory.path(),
                        SNAPSHOT_SCHEMA_VERSION,
                        cancelled.clone(),
                    )
                    .map(|(next, sealed)| (Some((next, directory)), sealed))
            }
            Some(active) => active
                .capture(&self.store, SNAPSHOT_SCHEMA_VERSION, cancelled.clone())
                .map(|record| (None, record)),
        };
        let publication =
            self.apply_extension(&mut wal.generation, extension, cancelled.clone())?;
        if rotate {
            self.prune_wal_history_if_due(&mut wal, publication, cancelled)?;
        }
        Ok(())
    }

    fn prune_wal_history_if_due(
        &self,
        wal: &mut WalCaptureState,
        publication: Publication,
        cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) -> io::Result<()> {
        if publication == Publication::CoverageGap {
            // 边界刚失效时维持旧代，留待下一次正常保留检查。
            wal.next_history_check = Some(Instant::now() + HISTORY_CHECK_INTERVAL);
            return Ok(());
        }
        if publication == Publication::CurrentGeneration
            && wal
                .next_history_check
                .is_some_and(|next| Instant::now() < next)
        {
            return Ok(());
        }
        let Some(active) = wal.generation.as_ref() else {
            return Ok(());
        };
        let result = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)
            .and_then(|now| {
                let cutoff = now
                    .as_secs()
                    .saturating_sub(u64::from(self.profile.retention_days) * 86_400);
                self.prune_generations_before(
                    active.archive_directory(),
                    active.base_manifest(),
                    cutoff,
                    cancelled,
                )
            });
        // 空闲期仍推进保留窗口。文件争用等暂时失败按日备份检查周期重试。
        let delay = if result.is_ok() {
            HISTORY_CHECK_INTERVAL
        } else {
            HISTORY_RETRY_INTERVAL
        };
        wal.next_history_check = Some(Instant::now() + delay);
        result
    }

    pub(super) fn prune_generations_before(
        &self,
        active_path: &Path,
        active: &BackupManifest,
        cutoff: u64,
        cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) -> io::Result<()> {
        if !self.status.recovery_eligible(active) {
            return Ok(());
        }
        let pending = continuous::pending_removals(&self.directory, &cancelled)?;
        let candidates = continuous::candidates(&self.directory)?;
        let expired = |candidate: &continuous::Candidate| {
            candidate.path != active_path && candidate.recovered_at() < cutoff
        };
        let has_expired = candidates.iter().any(expired);
        if pending.is_empty() && !has_expired {
            return Ok(());
        }
        // 活动代可以跨多次检查长期存在。沿用当初的内存清单前，须复验实际基线。
        if &verify_backup_bundle(active_path, cancelled.clone())? != active {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "active WAL base differs from its published manifest",
            ));
        }
        let mut first_failure = None;
        for retired in pending {
            let Some(result) = self.status.with_retention_permit(active, None, || {
                continuous::finish_removal(&retired, &cancelled)
            }) else {
                return first_failure.map_or(Ok(()), Err);
            };
            remember_cleanup_failure(&mut first_failure, result)?;
        }
        if !has_expired {
            return first_failure.map_or(Ok(()), Err);
        }
        let retained =
            codeagent_plugin_updates_and_operations::backup::retention::select_verified_history(
                self,
                active,
                candidates
                    .iter()
                    .filter(|candidate| candidate.path != active_path)
                    .map(|candidate| (candidate.path.as_path(), &candidate.base)),
                cancelled.clone(),
            )?;
        for candidate in candidates.iter().filter(|candidate| expired(candidate)) {
            if cancelled() {
                return Err(backup_io_error(BackupError::Cancelled));
            }
            if retained
                .as_ref()
                .is_some_and(|(path, _)| *path == candidate.path)
            {
                continue;
            }
            if self.status.guards_retention()
                && retained.is_none()
                && candidate
                    .record
                    .as_ref()
                    .is_some_and(|record| self.status.recovery_eligible(&record.replayed))
            {
                // 旧代仅靠回放仍可能有效，不能以基线不兼容为由清理其最后恢复位置。
                continue;
            }
            let Some(result) = self.status.with_retention_permit(
                active,
                retained.as_ref().map(|(_, manifest)| manifest),
                || continuous::remove_generation(&candidate.path, &cancelled),
            ) else {
                break;
            };
            remember_cleanup_failure(&mut first_failure, result)?;
        }
        first_failure.map_or(Ok(()), Err)
    }

    fn begin_generation(
        &self,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
        coverage_gap: Option<continuous::CoverageGapReason>,
    ) -> Result<(WalGeneration, TempDir), BackupError> {
        let directory = continuous::create_generation(&self.directory)?;
        if let Some(reason) = coverage_gap {
            continuous::mark_coverage_gap(directory.path(), reason)?;
        }
        let generation = self.store.begin_wal_generation(
            directory.path(),
            SNAPSHOT_SCHEMA_VERSION,
            cancelled,
        )?;
        Ok((generation, directory))
    }

    pub(super) fn apply_extension(
        &self,
        generation: &mut Option<WalGeneration>,
        extension: Result<Extension, BackupError>,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> io::Result<Publication> {
        let reseeded = matches!(
            &extension,
            Err(BackupError::WalLimitExceeded | BackupError::WalSourceChanged)
        );
        let (next, record) = match extension {
            Ok(extension) => extension,
            Err(error @ (BackupError::WalLimitExceeded | BackupError::WalSourceChanged)) => {
                // 保存旧发布点，从当前一致视图另立全量基线并记录归档缺口。
                let reason = if matches!(error, BackupError::WalLimitExceeded) {
                    continuous::CoverageGapReason::CaptureLimitExceeded
                } else {
                    continuous::CoverageGapReason::SourceGenerationChanged
                };
                let next = self
                    .begin_generation(cancelled, Some(reason))
                    .map_err(backup_io_error)?;
                tracing::warn!(
                    reason = reason.as_str(),
                    "continuous WAL coverage interrupted; verified standalone base established"
                );
                (Some(next), None)
            }
            Err(error) => return Err(backup_io_error(error)),
        };
        let publication = match next {
            Some((next, directory)) => {
                // 已验证的独立基线可直接恢复，空闲期间无需等待首个 WAL 片段。
                let _ = directory.keep();
                self.status.record_wal_base(next.base_manifest().clone());
                *generation = Some(next);
                if reseeded {
                    Publication::CoverageGap
                } else {
                    Publication::NewGeneration
                }
            }
            None => {
                if let Some(record) = record {
                    self.status.record_wal(record);
                }
                Publication::CurrentGeneration
            }
        };
        Ok(publication)
    }
}

fn remember_cleanup_failure(
    first: &mut Option<io::Error>,
    result: io::Result<()>,
) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Err(error),
        Err(error) => {
            // 独立条目继续清理。返回首个失败，确保同一活动归档代按短周期重试。
            first.get_or_insert(error);
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}
