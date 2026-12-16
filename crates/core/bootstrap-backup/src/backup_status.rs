//! 对外报告已发布且通过恢复校验的全量镜像、WAL 基线和增量位置。

use crate::backup_catalog::{is_backup_name, latest_verified};
use codeagent_plugin_session_management::storage::{
    BackupManifest, SessionDeletionFence, WalCaptureRecord,
};
use codeagent_plugin_updates_and_operations::backup::status::{
    BackupEvidence, BackupPositions, SessionBackupStatus,
};
use core_wire::BackupRecoveryTiming;
use std::{io, path::Path as FilePath};

#[derive(Clone, Default)]
pub struct BackupStatus {
    positions: BackupPositions<Manifest>,
    deletion_fence: Option<SessionDeletionFence>,
    pub retention_days: Option<u32>,
    pub last_recovery: Option<BackupRecoveryTiming>,
}

#[derive(Clone)]
struct Manifest(BackupManifest);

impl BackupEvidence for Manifest {
    fn completed_at(&self) -> u64 {
        self.0.completed_at_unix_seconds
    }

    fn recoverable_sequence(&self, session_id: &str) -> Option<i64> {
        self.0
            .sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .map(|session| session.last_event_sequence.unwrap_or_default())
    }
}

impl BackupStatus {
    pub fn guards_retention(&self) -> bool {
        self.deletion_fence.is_some()
    }

    pub fn with_retention_permit<T>(
        &self,
        active: &BackupManifest,
        retained: Option<&BackupManifest>,
        remove: impl FnOnce() -> T,
    ) -> Option<T> {
        match &self.deletion_fence {
            Some(fence) => fence.with_verified_retention(active, retained, remove),
            None => Some(remove()),
        }
    }

    pub fn with_deletion_fence(mut self, fence: SessionDeletionFence) -> Self {
        self.deletion_fence = Some(fence);
        self
    }

    pub fn recovery_eligible(&self, manifest: &BackupManifest) -> bool {
        self.deletion_fence
            .as_ref()
            .is_none_or(|fence| fence.allows_verified_manifest(manifest))
    }

    pub fn verify_previous(
        &self,
        directory: &FilePath,
        cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) {
        self.verify_candidates(directory, is_backup_name, cancelled);
    }

    pub fn verify_candidates(
        &self,
        directory: &FilePath,
        accepts_name: fn(&str) -> bool,
        cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) {
        match latest_verified(
            directory,
            accepts_name,
            |image| self.recovery_eligible(image),
            cancelled,
        ) {
            Ok(Some(manifest)) => self.record(manifest),
            Ok(None) => (),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
            Err(error) => tracing::warn!(%error, "could not verify previous backups"),
        }
    }

    pub fn record(&self, manifest: BackupManifest) {
        self.positions
            .record(Manifest(manifest), self.eligibility());
    }

    pub fn record_wal(&self, record: WalCaptureRecord) {
        self.positions.record_wal(
            Manifest(record.base),
            Manifest(record.replayed),
            self.eligibility(),
        );
    }

    pub fn record_wal_base(&self, manifest: BackupManifest) {
        self.positions
            .record_wal_base(Manifest(manifest), self.eligibility());
    }

    pub fn completed_at(&self) -> Option<u64> {
        self.positions.completed_at(self.eligibility())
    }

    pub fn diagnostic_times(&self) -> (Option<u64>, Option<u64>) {
        self.positions.diagnostic_times(self.eligibility())
    }

    pub fn recoverable_sequence(&self, session_id: &str) -> Option<i64> {
        self.positions
            .position(self.eligibility())
            .recoverable_sequence(session_id)
    }

    pub fn session_status<T>(
        &self,
        session_id: &str,
        primary: (Option<i64>, Option<T>),
        is_ready: impl FnOnce() -> bool,
    ) -> SessionBackupStatus<T> {
        self.positions
            .position(self.eligibility())
            .session_status(session_id, primary, self.eligibility(), is_ready)
    }

    fn eligibility(&self) -> impl Fn(&Manifest) -> bool + '_ {
        |manifest| self.recovery_eligible(&manifest.0)
    }
}

#[cfg(test)]
#[path = "../tests/unit/backup_status.rs"]
mod tests;
