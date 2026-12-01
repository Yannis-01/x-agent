//! 已提交的 Session 快照检查和单写入连接的唤醒信号。

use super::{SnapshotTrigger, SqliteStore, StorageError, StorageResult};
use rusqlite::{Connection, OptionalExtension, Transaction, hooks::Action};
use std::sync::{
    Arc, MutexGuard,
    atomic::{AtomicBool, Ordering},
};

pub(crate) struct SnapshotCommitNotifier {
    inserted_event: AtomicBool,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl SqliteStore {
    /// 本机服务在发布任何存储克隆前安装唤醒。待检查记录仍以持久表为准。
    pub fn with_snapshot_commit_notifier(
        mut self,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> StorageResult<Self> {
        let notifier = Arc::new(SnapshotCommitNotifier {
            inserted_event: AtomicBool::new(false),
            wake: Box::new(wake),
        });
        {
            let writer = self.connection.lock().map_err(|_| StorageError::Poisoned)?;
            let observed = notifier.clone();
            writer.update_hook(Some(move |action, database: &str, table: &str, _| {
                if matches!(action, Action::SQLITE_INSERT)
                    && database == "main"
                    && table == "events"
                {
                    observed.inserted_event.store(true, Ordering::Relaxed);
                }
            }));
        }
        self.snapshot_commit_notifier = Some(notifier);
        Ok(self)
    }

    pub fn has_snapshot_commit_notifier(&self) -> bool {
        self.snapshot_commit_notifier.is_some()
    }

    pub(crate) fn observe_snapshot_commit<T>(
        &self,
        writer: MutexGuard<'_, Connection>,
        result: StorageResult<T>,
        committed: bool,
    ) -> StorageResult<T> {
        // 插入钩子先于 COMMIT，也可能属于随后回滚的事务。只在确认提交后唤醒。
        let wake = self
            .snapshot_commit_notifier
            .as_ref()
            .filter(|notifier| notifier.inserted_event.swap(false, Ordering::Relaxed) && committed);
        drop(writer);
        if let Some(notifier) = wake {
            (notifier.wake)();
        }
        result
    }

    /// 有界、按会话分页读取未完成的快照检查。失败的早期会话不阻塞其它会话。
    pub fn pending_snapshot_sessions(&self, after: &str) -> StorageResult<Vec<String>> {
        self.with_read_connection(|connection| {
            let mut rows = connection.prepare_cached(
                "SELECT p.session_id FROM snapshot_pending_sessions p
                 JOIN sessions s USING(session_id)
                 WHERE p.session_id > ?1 AND s.state NOT IN ('RecoveryError', 'Recovering')
                 ORDER BY p.session_id LIMIT 32",
            )?;
            Ok(rows
                .query_map([after], |row| row.get(0))?
                .collect::<Result<_, _>>()?)
        })
    }

    /// 返回这次检查是否发布了新的快照。
    pub fn check_pending_snapshot(&self, session: &str, schema: &str) -> StorageResult<bool> {
        self.with_immediate_write_transaction(|tx| {
            if pending_head(tx, session)?.is_none() {
                return Ok(false);
            }
            let created_at: String =
                tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| {
                    row.get(0)
                })?;
            Ok(self
                .capture_snapshot_in(
                    tx,
                    session,
                    None,
                    schema,
                    SnapshotTrigger::Threshold,
                    &created_at,
                )?
                .is_some())
        })
    }
}

fn pending_head(tx: &Transaction<'_>, session: &str) -> StorageResult<Option<i64>> {
    Ok(tx
        .query_row(
            "SELECT last_sequence FROM snapshot_pending_sessions WHERE session_id = ?1",
            [session],
            |row| row.get(0),
        )
        .optional()?)
}

#[cfg(test)]
#[path = "../../../tests/unit/storage/snapshots/pending/tests.rs"]
mod tests;
