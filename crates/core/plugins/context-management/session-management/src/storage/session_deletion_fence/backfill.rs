//! 启动时从健康主库已有的持久删除回执补齐护栏。

use super::{SessionDeletionFence, digest, invalid_fence};
use crate::storage::{SqliteStore, StorageError, StorageResult};
use rusqlite::{Connection, TransactionBehavior, params};

const PAGE_SIZE: i64 = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Coverage {
    Unknown = 0,
    Importing = 1,
    Complete = 2,
}

impl Coverage {
    pub(super) fn load(connection: &Connection) -> StorageResult<Self> {
        match connection.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))? {
            0 => Ok(Self::Unknown),
            1 => Ok(Self::Importing),
            2 => Ok(Self::Complete),
            _ => Err(invalid_fence()),
        }
    }

    fn save(self, connection: &Connection) -> StorageResult<()> {
        connection.pragma_update(None, "user_version", self as i64)?;
        Ok(())
    }
}

impl SessionDeletionFence {
    /// 只在首次健康启动的实例锁内执行。单页上限固定，失败后可以重试同一批记录。
    pub fn backfill_from_primary(&self, store: &SqliteStore) -> StorageResult<()> {
        {
            let mut state = self.0.lock().map_err(|_| StorageError::Poisoned)?;
            if state.backfill == Coverage::Complete {
                return Ok(());
            }
            Coverage::Importing.save(&state.connection)?;
            state.backfill = Coverage::Importing;
        }
        let mut last_id = String::new();
        loop {
            let ids = read_receipt_page(store, &last_id)?;
            let Some(last) = ids.last() else { break };
            let keys: Vec<_> = ids.iter().map(|id| digest(id)).collect();
            let mut state = self.0.lock().map_err(|_| StorageError::Poisoned)?;
            let tx = state
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut insert = tx.prepare_cached(
                    "INSERT INTO deletion_fences (session_digest) VALUES (?1)
                     ON CONFLICT(session_digest) DO NOTHING",
                )?;
                for key in &keys {
                    insert.execute([key.as_slice()])?;
                }
            }
            tx.commit()?;
            state.digests.0.extend(keys);
            last_id.clone_from(last);
        }
        let mut state = self.0.lock().map_err(|_| StorageError::Poisoned)?;
        Coverage::Complete.save(&state.connection)?;
        state.backfill = Coverage::Complete;
        Ok(())
    }

    pub fn allows_automatic_recovery(&self) -> StorageResult<bool> {
        let state = self.0.lock().map_err(|_| StorageError::Poisoned)?;
        // 明知之前的补录中断时，只有健康主库可以补足其余回执。
        Ok(state.backfill != Coverage::Importing)
    }

    /// 曾经成功打开主库的实例，即使主文件丢失也不能初始化为空库。
    pub fn expects_existing_primary(&self) -> StorageResult<bool> {
        let state = self.0.lock().map_err(|_| StorageError::Poisoned)?;
        Ok(state.backfill != Coverage::Unknown)
    }
}

fn read_receipt_page(store: &SqliteStore, after: &str) -> StorageResult<Vec<String>> {
    store.with_read_connection(|connection| {
        let mut statement = connection.prepare_cached(
            "SELECT r.session_id FROM session_delete_receipts r
             WHERE r.session_id > ?1
               AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.session_id = r.session_id)
             ORDER BY r.session_id LIMIT ?2",
        )?;
        // 过期只结束 HTTP 回执重放资格，主库中的已提交回执仍可证明历史删除。
        Ok(statement
            .query_map(params![after, PAGE_SIZE], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?)
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/storage/session_deletion_fence/backfill/tests.rs"]
mod tests;
