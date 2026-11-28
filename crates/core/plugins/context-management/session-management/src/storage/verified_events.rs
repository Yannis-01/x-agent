//! 将现有已校验的 SQLite 读取事务映射为通用持久事件端口。

use crate::storage::SqliteStore;
use core_contracts::{
    MAX_EVENT_PAGE_SIZE, VerifiedEventPage, VerifiedEventReadError, VerifiedEventReader,
};

impl VerifiedEventReader for SqliteStore {
    fn event_head(&self, session: &str) -> Result<Option<i64>, VerifiedEventReadError> {
        SqliteStore::event_head(self, session).map_err(|_| VerifiedEventReadError::Unavailable)
    }

    fn event_position_exists(
        &self,
        session: &str,
        sequence: i64,
    ) -> Result<bool, VerifiedEventReadError> {
        if sequence < 0 {
            return Err(VerifiedEventReadError::InvalidBounds);
        }
        SqliteStore::event_position_exists(self, session, sequence)
            .map_err(|_| VerifiedEventReadError::Unavailable)
    }

    fn read_verified_events(
        &self,
        session: &str,
        after_sequence: i64,
        limit: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError> {
        if after_sequence < 0 || !(1..=MAX_EVENT_PAGE_SIZE + 1).contains(&limit) {
            // 保证 SQLite 不会把负数或溢出后得到的负数解释为无限制读取。
            return Err(VerifiedEventReadError::InvalidBounds);
        }
        SqliteStore::read_verified_events(self, session, after_sequence, limit as i64)
            .map_err(|_| VerifiedEventReadError::Unavailable)
    }
}
