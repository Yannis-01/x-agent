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
    BackupEventPosition, BackupManifest, SessionDeletionFence, UncoveredEventTimes,
    WalCaptureRecord,
};
use core_contracts::{EventCursor, SessionId};
use serde::Serialize;
use std::{io, path::Path as FilePath, sync::Arc};
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct BackupStatus {
    positions: watch::Sender<BackupPosition>,
    deletion_fence: Option<SessionDeletionFence>,
    pub(crate) retention_days: Option<u32>,
    pub(crate) last_recovery: Option<BackupRecoveryTiming>,
}

#[derive(Clone, Default)]
struct BackupPosition {
    full: Option<Arc<BackupManifest>>,
    wal_base: Option<Arc<BackupManifest>>,
    incremental: Option<Arc<BackupManifest>>,
}

impl BackupPosition {
    fn full_manifest(&self) -> Option<&Arc<BackupManifest>> {
        self.full.as_ref().or(self.wal_base.as_ref())
    }

    fn recoverable_sequence(&self, session_id: &str) -> Option<i64> {
        [&self.full, &self.wal_base, &self.incremental]
            .into_iter()
            .flatten()
            .filter_map(|manifest| {
                manifest
                    .sessions
                    .iter()
                    .find(|session| session.session_id == session_id)
                    .map(|session| session.last_event_sequence.unwrap_or_default())
            })
            .max()
    }

    fn retain_eligible(&mut self, status: &BackupStatus) {
        for candidate in [&mut self.full, &mut self.wal_base, &mut self.incremental] {
            if candidate
                .as_ref()
                .is_some_and(|manifest| !status.recovery_eligible(manifest))
            {
                *candidate = None;
            }
        }
    }
}

impl Default for BackupStatus {
    fn default() -> Self {
        Self {
            positions: watch::channel(BackupPosition::default()).0,
            deletion_fence: None,
            retention_days: None,
            last_recovery: None,
        }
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
        self.positions.send_if_modified(|current| {
            if !self.recovery_eligible(&manifest)
                || current.full.as_ref().is_some_and(|previous| {
                    previous.completed_at_unix_seconds > manifest.completed_at_unix_seconds
                        && self.recovery_eligible(previous)
                })
            {
                return false;
            }
            current.full = Some(Arc::new(manifest));
            true
        });
    }

    pub(super) fn record_wal(&self, record: WalCaptureRecord) {
        self.positions.send_modify(|current| {
            if self.recovery_eligible(&record.base) {
                current.wal_base = Some(Arc::new(record.base));
            }
            if self.recovery_eligible(&record.replayed) {
                current.incremental = Some(Arc::new(record.replayed));
            }
        });
    }

    pub(super) fn record_wal_base(&self, manifest: BackupManifest) {
        self.positions.send_modify(|current| {
            if self.recovery_eligible(&manifest) {
                current.wal_base = Some(Arc::new(manifest));
                current.incremental = None;
            }
        });
    }

    pub(crate) fn completed_at(&self) -> Option<u64> {
        self.position()
            .full_manifest()
            .map(|manifest| manifest.completed_at_unix_seconds)
    }

    pub(super) fn diagnostic_times(&self) -> (Option<u64>, Option<u64>) {
        let position = self.position();
        (
            position
                .full_manifest()
                .map(|manifest| manifest.completed_at_unix_seconds),
            position
                .incremental
                .as_ref()
                .map(|manifest| manifest.completed_at_unix_seconds),
        )
    }

    fn position(&self) -> BackupPosition {
        let mut current = self.positions.borrow().clone();
        // 刚确认删除时，即使新的备份尚未完成，旧游标也不能继续作为恢复证据。
        current.retain_eligible(self);
        current
    }
}

#[derive(Serialize)]
struct SessionBackupStatus {
    last_successful_full_backup_unix_seconds: Option<u64>,
    recoverable_cursor: Option<String>,
    current_cursor: Option<String>,
    possible_event_loss_window: Option<UncoveredEventTimes>,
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
    let mut position = status.position();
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
    let cursor = |sequence| {
        EventCursor::new(SessionId::from(session_id.as_str()), sequence)
            .ok()
            .map(|cursor| cursor.to_string())
    };
    // 查询事件尾部时可能发生删除，撤销失效清单，也弃用基于旧游标计算的时间区间。
    position.retain_eligible(&status);
    let current_recoverable_sequence = position.recoverable_sequence(&session_id);
    // 请求进行中也可能锁存主库故障。已验证镜像的位置不受影响。
    let is_ready = primary_mode && store.runtime_fault().is_none();
    Json(SessionBackupStatus {
        last_successful_full_backup_unix_seconds: position
            .full_manifest()
            .map(|manifest| manifest.completed_at_unix_seconds),
        recoverable_cursor: current_recoverable_sequence.and_then(cursor),
        current_cursor: primary.head.filter(|_| is_ready).and_then(cursor),
        possible_event_loss_window: (is_ready
            && current_recoverable_sequence == recoverable_sequence)
            .then_some(primary.uncovered)
            .flatten(),
    })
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
