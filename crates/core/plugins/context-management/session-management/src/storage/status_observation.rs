//! 状态面板使用同一 SQLite 读快照，只返回全库聚合值。

use crate::storage::{SqliteStore, StorageError, StorageResult};

#[cfg(test)]
#[path = "../../tests/unit/storage/status_observation/tests.rs"]
mod tests;

pub struct StorageObservation {
    pub allocated_bytes: u64,
    pub reusable_bytes: u64,
    pub activity: Option<QueueObservation>,
}

pub struct QueueObservation {
    pub active_turns: u64,
    pub queued_turns: u64,
}

impl SqliteStore {
    pub fn status_observation(&self, include_activity: bool) -> StorageResult<StorageObservation> {
        self.with_read_transaction(|snapshot| {
            let page_size: u64 = snapshot.query_row("PRAGMA page_size", [], |row| row.get(0))?;
            let allocated: u64 = snapshot.query_row("PRAGMA page_count", [], |row| row.get(0))?;
            let reusable: u64 =
                snapshot.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
            let Some(allocated_bytes) = allocated.checked_mul(page_size) else {
                return Err(StorageError::Conflict("invalid SQLite page totals".into()));
            };
            if reusable > allocated {
                return Err(StorageError::Conflict(
                    "invalid SQLite free page count".into(),
                ));
            }
            let activity = if include_activity {
                // Running 队列项持有执行槽，包含正在等待审批、暂停及对账的 Turn。
                Some(snapshot.query_row(
                    "SELECT COUNT(*) FILTER (WHERE state = 'Running'),
                            COUNT(*) FILTER (WHERE state IN ('Admitted', 'Queued'))
                     FROM queue_entries",
                    [],
                    |row| {
                        Ok(QueueObservation {
                            active_turns: row.get(0)?,
                            queued_turns: row.get(1)?,
                        })
                    },
                )?)
            } else {
                None
            };
            Ok(StorageObservation {
                allocated_bytes,
                reusable_bytes: reusable * page_size,
                activity,
            })
        })
    }
}
