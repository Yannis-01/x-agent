//! 对外报告已发布且通过恢复校验的全量镜像、WAL 基线和增量位置。

use super::backup_catalog::{is_backup_name, latest_verified};
use crate::{BackupRecoveryTiming, ErrorResponse, ServerState, ServiceState};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use codeagent_plugin_session_management::storage::{
    BackupEventPosition, BackupManifest, SessionDeletionFence, WalCaptureRecord,
};
use codeagent_plugin_updates_and_operations::backup::status::{BackupEvidence, BackupPositions};
use std::{io, path::Path as FilePath};

#[derive(Clone, Default)]
pub(crate) struct BackupStatus {
    positions: BackupPositions<Manifest>,
    deletion_fence: Option<SessionDeletionFence>,
    pub(crate) retention_days: Option<u32>,
    pub(crate) last_recovery: Option<BackupRecoveryTiming>,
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
    pub(super) fn guards_retention(&self) -> bool {
        self.deletion_fence.is_some()
    }

    pub(super) fn with_retention_permit<T>(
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

    pub(super) fn with_deletion_fence(mut self, fence: SessionDeletionFence) -> Self {
        self.deletion_fence = Some(fence);
        self
    }

    pub(super) fn recovery_eligible(&self, manifest: &BackupManifest) -> bool {
        self.deletion_fence
            .as_ref()
            .is_none_or(|fence| fence.allows_verified_manifest(manifest))
    }

    pub(super) fn verify_previous(
        &self,
        directory: &FilePath,
        cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) {
        self.verify_candidates(directory, is_backup_name, cancelled);
    }

    pub(super) fn verify_candidates(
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
    pub(super) fn record(&self, manifest: BackupManifest) {
        self.positions
            .record(Manifest(manifest), self.eligibility());
    }

    pub(super) fn record_wal(&self, record: WalCaptureRecord) {
        self.positions.record_wal(
            Manifest(record.base),
            Manifest(record.replayed),
            self.eligibility(),
        );
    }

    pub(super) fn record_wal_base(&self, manifest: BackupManifest) {
        self.positions
            .record_wal_base(Manifest(manifest), self.eligibility());
    }

    pub(crate) fn completed_at(&self) -> Option<u64> {
        self.positions.completed_at(self.eligibility())
    }

    pub(super) fn diagnostic_times(&self) -> (Option<u64>, Option<u64>) {
        self.positions.diagnostic_times(self.eligibility())
    }

    fn eligibility(&self) -> impl Fn(&Manifest) -> bool + '_ {
        |manifest| self.recovery_eligible(&manifest.0)
    }
}

/// 本机访问层在路由处理之前校验读权限和路径对应的 Session 归属。
pub(crate) async fn get_session_backup(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    Extension(status): Extension<BackupStatus>,
    Extension(mode): Extension<ServiceState>,
) -> Response {
    let Some(store) = state.storage else {
        return storage_unavailable();
    };
    // 先读取镜像清单，再观察当前事件尾部。只使用就绪主库的事件位置。
    let position = status.positions.position(status.eligibility());
    let recoverable_sequence = position.recoverable_sequence(&session_id);
    let primary_mode = mode == ServiceState::Ready;
    let requested = session_id.clone();
    let read_store = store.clone();
    let primary = match tokio::task::spawn_blocking(move || {
        if primary_mode && read_store.runtime_fault().is_none() {
            let position = read_store.backup_event_position(&requested, recoverable_sequence);
            if read_store.runtime_fault().is_none() {
                return position;
            }
        }
        // 故障后的备份证据独立于事件表，只需复核请求的会话仍存在。
        read_store.session_exists(&requested).map(|exists| {
            exists.then_some(BackupEventPosition {
                head: None,
                uncovered: None,
            })
        })
    })
    .await
    {
        Ok(Ok(Some(primary))) => primary,
        Ok(Ok(None)) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse::new("not_found", "resource not found", false)),
            )
                .into_response();
        }
        _ => return storage_unavailable(),
    };
    Json(position.session_status(
        &session_id,
        (primary.head, primary.uncovered),
        status.eligibility(),
        || primary_mode && store.runtime_fault().is_none(),
    ))
    .into_response()
}

fn storage_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "session event position is unavailable",
            true,
        )),
    )
        .into_response()
}

#[cfg(test)]
#[path = "../../tests/unit/service/backup_status/tests.rs"]
mod tests;
