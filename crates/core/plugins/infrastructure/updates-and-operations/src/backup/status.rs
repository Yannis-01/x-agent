//! 已验证全量镜像、WAL 基线和增量备份的恢复状态。

use core_contracts::{EventCursor, SessionId};
use serde::Serialize;
use std::sync::Arc;
use tokio::sync::watch;

pub trait BackupEvidence: Clone {
    fn completed_at(&self) -> u64;
    fn recoverable_sequence(&self, session_id: &str) -> Option<i64>;
}

#[derive(Clone)]
pub struct BackupPositions<M> {
    positions: watch::Sender<BackupPosition<M>>,
}

impl<M> Default for BackupPositions<M> {
    fn default() -> Self {
        Self {
            positions: watch::channel(BackupPosition {
                full: None,
                wal_base: None,
                incremental: None,
            })
            .0,
        }
    }
}

#[derive(Clone)]
pub struct BackupPosition<M> {
    full: Option<Arc<M>>,
    wal_base: Option<Arc<M>>,
    incremental: Option<Arc<M>>,
}

impl<M: BackupEvidence> BackupPosition<M> {
    pub fn completed_at(&self) -> Option<u64> {
        self.full_manifest().map(|manifest| manifest.completed_at())
    }

    fn full_manifest(&self) -> Option<&Arc<M>> {
        self.full.as_ref().or(self.wal_base.as_ref())
    }

    pub fn recoverable_sequence(&self, session_id: &str) -> Option<i64> {
        [&self.full, &self.wal_base, &self.incremental]
            .into_iter()
            .flatten()
            .filter_map(|manifest| manifest.recoverable_sequence(session_id))
            .max()
    }

    fn retain_eligible(&mut self, eligible: impl Fn(&M) -> bool) {
        for candidate in [&mut self.full, &mut self.wal_base, &mut self.incremental] {
            if candidate
                .as_ref()
                .is_some_and(|manifest| !eligible(manifest))
            {
                *candidate = None;
            }
        }
    }
}

impl<M: BackupEvidence> BackupPositions<M> {
    pub fn record(&self, manifest: M, eligible: impl Fn(&M) -> bool) {
        self.positions.send_if_modified(|current| {
            if !eligible(&manifest)
                || current.full.as_ref().is_some_and(|previous| {
                    previous.completed_at() > manifest.completed_at() && eligible(previous)
                })
            {
                return false;
            }
            current.full = Some(Arc::new(manifest));
            true
        });
    }

    pub fn record_wal(&self, base: M, replayed: M, eligible: impl Fn(&M) -> bool) {
        self.positions.send_modify(|current| {
            if eligible(&base) {
                current.wal_base = Some(Arc::new(base));
            }
            if eligible(&replayed) {
                current.incremental = Some(Arc::new(replayed));
            }
        });
    }

    pub fn record_wal_base(&self, manifest: M, eligible: impl Fn(&M) -> bool) {
        self.positions.send_modify(|current| {
            if eligible(&manifest) {
                current.wal_base = Some(Arc::new(manifest));
                current.incremental = None;
            }
        });
    }

    pub fn completed_at(&self, eligible: impl Fn(&M) -> bool) -> Option<u64> {
        self.position(eligible).completed_at()
    }

    pub fn diagnostic_times(&self, eligible: impl Fn(&M) -> bool) -> (Option<u64>, Option<u64>) {
        let position = self.position(eligible);
        (
            position.completed_at(),
            position
                .incremental
                .as_ref()
                .map(|manifest| manifest.completed_at()),
        )
    }

    pub fn position(&self, eligible: impl Fn(&M) -> bool) -> BackupPosition<M> {
        let mut current = self.positions.borrow().clone();
        // 刚确认删除时，即使新的备份尚未完成，旧游标也不能继续作为恢复证据。
        current.retain_eligible(eligible);
        current
    }
}

#[derive(Serialize)]
pub struct SessionBackupStatus<T> {
    last_successful_full_backup_unix_seconds: Option<u64>,
    recoverable_cursor: Option<String>,
    current_cursor: Option<String>,
    possible_event_loss_window: Option<T>,
}

impl<M: BackupEvidence> BackupPosition<M> {
    pub fn session_status<T>(
        mut self,
        session_id: &str,
        primary: (Option<i64>, Option<T>),
        eligible: impl Fn(&M) -> bool,
        is_ready: impl FnOnce() -> bool,
    ) -> SessionBackupStatus<T> {
        let recoverable_sequence = self.recoverable_sequence(session_id);
        let cursor = |sequence| {
            EventCursor::new(SessionId::from(session_id), sequence)
                .ok()
                .map(|cursor| cursor.to_string())
        };
        // 查询事件尾部时可能发生删除，撤销失效清单，也弃用基于旧游标计算的时间区间。
        self.retain_eligible(eligible);
        let current_recoverable_sequence = self.recoverable_sequence(session_id);
        // 请求进行中也可能锁存主库故障。已验证镜像的位置不受影响。
        let is_ready = is_ready();
        SessionBackupStatus {
            last_successful_full_backup_unix_seconds: self.completed_at(),
            recoverable_cursor: current_recoverable_sequence.and_then(cursor),
            current_cursor: primary.0.filter(|_| is_ready).and_then(cursor),
            possible_event_loss_window: (is_ready
                && current_recoverable_sequence == recoverable_sequence)
                .then_some(primary.1)
                .flatten(),
        }
    }
}
