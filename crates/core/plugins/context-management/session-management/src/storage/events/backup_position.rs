//! 同一 SQLite 读快照中的主库游标和未备份事件的时间边界。

use super::read_event_head;
use crate::storage::{
    SqliteStore, StorageError, StorageResult, session_recovery::require_session_writable,
};
use rusqlite::params;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackupEventPosition {
    /// 隔离会话仍存在，但无法提供可信的主库位置。
    pub head: Option<i64>,
    pub uncovered: Option<UncoveredEventTimes>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct UncoveredEventTimes {
    pub earliest_unix_millis: u64,
    pub latest_unix_millis: u64,
}

impl SqliteStore {
    /// 只有游标之后每一个事件都存在且时间有效，才报告可能丢失的事件时间。
    pub fn backup_event_position(
        &self,
        session_id: &str,
        recoverable: Option<i64>,
    ) -> StorageResult<Option<BackupEventPosition>> {
        self.with_read_transaction(|snapshot| {
            // 用同一个 SQLite 读快照判断隔离、事件尾部和时间区间。
            match require_session_writable(snapshot, session_id) {
                Err(StorageError::SessionRecoveryRequired) => {
                    return Ok(Some(BackupEventPosition {
                        head: None,
                        uncovered: None,
                    }));
                }
                result => result?,
            }
            let Some(head) = read_event_head(snapshot, session_id)? else {
                return Ok(None);
            };
            let Some(recoverable) = recoverable.filter(|&seq| 0 <= seq && seq < head) else {
                return Ok(Some(BackupEventPosition {
                    head: Some(head),
                    uncovered: None,
                }));
            };
            let (present, timed, earliest, latest) = snapshot.query_row(
                UNCOVERED_TIMES,
                params![session_id, recoverable, head],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<u64>>(2)?,
                        row.get::<_, Option<u64>>(3)?,
                    ))
                },
            )?;
            let uncovered = match (earliest, latest) {
                (Some(earliest_unix_millis), Some(latest_unix_millis))
                    if present == head - recoverable && present == timed =>
                {
                    Some(UncoveredEventTimes {
                        earliest_unix_millis,
                        latest_unix_millis,
                    })
                }
                _ => None,
            };
            Ok(Some(BackupEventPosition {
                head: Some(head),
                uncovered,
            }))
        })
    }
}

// 时间来自领域事实的 UTC 时间戳。拒绝 SQLite 会宽松归一化的非法日期与非规范格式。
// 毫秒以下精度向范围外舍入，时间戳回拨时仍保留整个未备份区间。
const UNCOVERED_TIMES: &str = "
WITH raw AS (
    SELECT occurred_at, substr(occurred_at, 1, 19) AS seconds,
           CASE WHEN length(occurred_at) = 20 THEN ''
                ELSE substr(occurred_at, 21, length(occurred_at) - 21) END AS fraction
    FROM events
    WHERE session_id = ?1 AND sequence > ?2 AND sequence <= ?3 AND typeof(sequence) = 'integer'
),
converted AS (
    SELECT CASE WHEN substr(occurred_at, -1) = 'Z'
                      AND (length(occurred_at) = 20 OR
                           (length(occurred_at) BETWEEN 22 AND 30
                            AND substr(occurred_at, 20, 1) = '.'
                            AND fraction NOT GLOB '*[^0-9]*'))
                      AND strftime('%Y-%m-%dT%H:%M:%S', seconds, '+0 seconds') = seconds
                      AND unixepoch(seconds) >= 0
                 THEN unixepoch(seconds) * 1000 + CAST(substr(fraction || '000', 1, 3) AS INTEGER)
                END AS floor_ms,
           CASE WHEN substr(fraction, 4) GLOB '*[1-9]*' THEN 1 ELSE 0 END AS rounded
    FROM raw
)
SELECT count(*), count(floor_ms), min(floor_ms), max(floor_ms + rounded) FROM converted";

#[cfg(test)]
#[path = "../../../tests/unit/storage/events/backup_position/tests.rs"]
mod tests;
