//! SSE 事件总线的 SQLite 短期回放窗口：独立表 `event_backlog` 领域方法与
//! `core_contracts::EventService` 实现。
//!
//! 表与 Core `events` 表的序号空间、主键和校验语义完全隔离：`sequence` 是
//! EventBus 进程内全局单调递增序号，不做连续性校验、不触发隔离。三层写满
//! 防护（条数 / TTL / 字节阈值）只作用于本表；超阈值只确认 LiveOnly，
//! 保留 outbox 待重试并拒绝完整恢复承诺。流式增量不进入本模块。

#![allow(clippy::too_many_arguments)]

use super::*;
use core_contracts::sse_event::{
    EventPersistence, EventService, ReplayOutcome, ReplayStrategy, ServerEvent,
};
use rusqlite::{OptionalExtension, params};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const TARGET: &str = "codeagent_sse_event_bus";

/// `event_backlog` 表的容量治理配置（写满三层防护参数）。
#[derive(Clone, Copy, Debug)]
pub struct EventBacklogConfig {
    /// 事件存活时间（毫秒），到期清理。
    pub ttl_ms: u64,
    /// 最大事件条目数，超出按 sequence 淘汰最旧。
    pub max_entries: u64,
    /// SSE 表及索引已分配页面阈值，不包含主库其它表、freelist 或 WAL。
    pub max_db_bytes: u64,
    /// 降级后探测恢复间隔（秒）。
    pub probe_interval_s: u64,
}

impl Default for EventBacklogConfig {
    fn default() -> Self {
        Self {
            ttl_ms: 30 * 60 * 1000,
            max_entries: 50_000,
            max_db_bytes: 64 * 1024 * 1024,
            probe_interval_s: 60,
        }
    }
}

/// 触发三层清理的 append 计数周期。
const CLEANUP_INTERVAL: u64 = 1000;
/// 字节阈值触发时的激进 TTL（毫秒）。
const AGGRESSIVE_TTL_MS: u64 = 5 * 60 * 1000;

/// SQLite 事件持久化服务：经 `SqliteStore` 领域方法访问独立表。
///
/// 发布返回持久确认或 LiveOnly，降级后按探测间隔尝试恢复。
/// 工作线程每 `CLEANUP_INTERVAL` 次写入及空闲维护时清理窗口。
pub struct SqliteEventBacklog {
    store: SqliteStore,
    config: EventBacklogConfig,
    appends: AtomicU64,
    degraded: AtomicBool,
    replay_incomplete: AtomicBool,
    last_probe: Mutex<Option<Instant>>,
}

impl SqliteEventBacklog {
    /// 创建 SQLite 事件持久化服务。
    pub fn new(store: SqliteStore, config: EventBacklogConfig) -> Self {
        Self {
            store,
            config,
            appends: AtomicU64::new(0),
            degraded: AtomicBool::new(false),
            replay_incomplete: AtomicBool::new(false),
            last_probe: Mutex::new(None),
        }
    }

    fn degrade(&self, reason: &'static str) {
        if self.degraded.swap(true, Ordering::Release) {
            return;
        }
        tracing::warn!(
            target: TARGET,
            reason,
            threshold = self.config.max_db_bytes,
            "sqlite.degraded"
        );
    }

    fn recover(&self) {
        if self.degraded.swap(false, Ordering::Acquire) {
            tracing::info!(target: TARGET, "sqlite.recovered");
        }
    }

    /// 降级状态下按探测间隔放行一次真实写入作为恢复探测。
    fn probe_due(&self) -> bool {
        let interval = Duration::from_secs(self.config.probe_interval_s.max(1));
        let mut last = self
            .last_probe
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match *last {
            Some(previous) if previous.elapsed() < interval => false,
            _ => {
                *last = Some(Instant::now());
                true
            }
        }
    }

    /// 三层清理：① 条数上限 ② TTL 过期 ③ 字节阈值（激进淘汰 → 降级纯内存）。
    fn cleanup_if_needed(&self) -> bool {
        let config = self.config;
        let store = self.store.clone();
        let result = (|| -> StorageResult<()> {
            // ① 条数上限：按 sequence 升序删最旧。
            let count = store.event_backlog_count()?;
            if count > config.max_entries {
                store.cleanup_event_backlog_entries(config.max_entries)?;
            }
            // ② TTL 过期：走 idx_backlog_created 索引。
            let now = now_unix_millis();
            let cutoff = now.saturating_sub(config.ttl_ms as i64);
            store.cleanup_event_backlog_ttl(cutoff)?;
            store.cleanup_sse_outbox(cutoff, config.max_entries)?;
            // ③ 字节阈值：激进淘汰后仍超则降级纯内存。
            if store.event_backlog_allocated_bytes()? > config.max_db_bytes {
                let aggressive_cutoff = now.saturating_sub(AGGRESSIVE_TTL_MS as i64);
                store.cleanup_event_backlog_ttl(aggressive_cutoff)?;
                store.cleanup_event_backlog_entries(config.max_entries / 2)?;
                if store.event_backlog_allocated_bytes()? > config.max_db_bytes {
                    return Err(StorageError::Conflict(
                        "event backlog sqlite bytes threshold exceeded".into(),
                    ));
                }
            }
            Ok(())
        })();
        if result.is_err() {
            self.degrade("db_full");
        }
        result.is_ok()
    }
}

impl EventService for SqliteEventBacklog {
    fn maintain(&self) {
        self.cleanup_if_needed();
    }
    fn degraded(&self) -> bool {
        self.degraded.load(Ordering::Acquire)
    }

    fn find_source(
        &self,
        source_id: &str,
    ) -> Result<Option<ServerEvent>, core_contracts::sse_event::EventAppendError> {
        self.store
            .with_read_connection(|connection| {
                let saved: Option<Option<String>> = connection
                    .query_row(
                        "SELECT committed_event_json FROM sse_outbox WHERE source_id=?1",
                        [source_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                let saved = saved.ok_or_else(|| StorageError::NotFound("sse source".into()))?;
                saved
                    .map(|json| {
                        serde_json::from_str(&json)
                            .map_err(|error| StorageError::Conflict(error.to_string()))
                    })
                    .transpose()
            })
            .map_err(|error| {
                if matches!(error, StorageError::NotFound(_)) {
                    core_contracts::sse_event::EventAppendError::SourceInvalidated
                } else {
                    core_contracts::sse_event::EventAppendError::Unavailable
                }
            })
    }
    fn append(&self, event: &ServerEvent) {
        let _ = self.append_confirmed(event);
    }

    fn append_confirmed(
        &self,
        event: &ServerEvent,
    ) -> Result<EventPersistence, core_contracts::sse_event::EventAppendError> {
        if self.degraded.load(Ordering::Acquire) && !self.probe_due() {
            self.replay_incomplete.store(true, Ordering::Release);
            return Ok(EventPersistence::LiveOnly);
        }
        let reset = self.replay_incomplete.load(Ordering::Acquire);
        match self.store.append_event_backlog_with_reset(event, reset) {
            Ok(()) => {
                self.replay_incomplete.store(false, Ordering::Release);
                let appends = self.appends.fetch_add(1, Ordering::AcqRel) + 1;
                let needs_cleanup = self.degraded.load(Ordering::Acquire)
                    || appends.is_multiple_of(CLEANUP_INTERVAL);
                if !needs_cleanup || self.cleanup_if_needed() {
                    self.recover();
                }
                Ok(EventPersistence::Persisted)
            }
            Err(StorageError::NotFound(_)) => {
                Err(core_contracts::sse_event::EventAppendError::SourceInvalidated)
            }
            Err(StorageError::SseSourceOutOfOrder) => {
                Err(core_contracts::sse_event::EventAppendError::SourceOutOfOrder)
            }
            Err(error) => {
                self.replay_incomplete.store(true, Ordering::Release);
                let reason = if matches!(
                    &error,
                    StorageError::Sqlite(rusqlite::Error::SqliteFailure(cause, _))
                        if cause.code == rusqlite::ErrorCode::DiskFull
                ) {
                    "disk_full"
                } else {
                    "write_error"
                };
                tracing::warn!(target: TARGET, reason, %error, "sqlite.append_failed");
                self.degrade(reason);
                Ok(EventPersistence::LiveOnly)
            }
        }
    }

    fn replay_all(&self, after: Option<u64>) -> ReplayOutcome {
        if self.replay_incomplete.load(Ordering::Acquire) {
            return ReplayOutcome {
                events: Vec::new(),
                truncated: true,
            };
        }
        match self.store.replay_event_backlog_all(after) {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::warn!(target: TARGET, %error, "sqlite.replay_failed");
                ReplayOutcome {
                    events: Vec::new(),
                    truncated: after.is_some(),
                }
            }
        }
    }

    fn replay_session(&self, session_id: &str, after: Option<u64>) -> ReplayOutcome {
        if self.replay_incomplete.load(Ordering::Acquire) {
            return ReplayOutcome {
                events: Vec::new(),
                truncated: true,
            };
        }
        match self.store.replay_event_backlog_session(session_id, after) {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::warn!(target: TARGET, %error, "sqlite.replay_failed");
                ReplayOutcome {
                    events: Vec::new(),
                    truncated: after.is_some(),
                }
            }
        }
    }

    fn ensure_ready(&self) {
        match self.store.event_backlog_integrity_ok() {
            Ok(true) => {}
            Ok(false) => {
                // 只重建本表：Core `events` 权威表归恢复体系管辖，此处不触碰。
                tracing::warn!(target: TARGET, "sqlite.integrity_check_failed");
                if let Err(error) = self.store.recreate_event_backlog() {
                    tracing::warn!(target: TARGET, %error, "sqlite.recreate_failed");
                }
            }
            Err(error) => {
                tracing::warn!(target: TARGET, %error, "sqlite.integrity_check_error");
            }
        }
        self.degraded.store(false, Ordering::Release);
    }

    fn max_sequence(&self) -> u64 {
        self.store.max_event_backlog_sequence().unwrap_or(0)
    }
}

fn now_unix_millis() -> i64 {
    let now = OffsetDateTime::now_utc();
    now.unix_timestamp() * 1000 + i64::from(now.nanosecond()) / 1_000_000
}

fn created_at_millis(created_at: &str) -> i64 {
    OffsetDateTime::parse(created_at, &Rfc3339)
        .map(|time| time.unix_timestamp() * 1000 + i64::from(time.nanosecond()) / 1_000_000)
        .unwrap_or_else(|_| now_unix_millis())
}

fn millis_to_rfc3339(millis: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
        .map_err(|_| ())
        .and_then(|time| time.format(&Rfc3339).map_err(|_| ()))
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into())
}

impl SqliteStore {
    /// 追加一条事件（幂等：同 id 重写）。
    pub fn append_event_backlog(&self, event: &ServerEvent) -> StorageResult<()> {
        self.append_event_backlog_with_reset(event, false)
    }

    fn append_event_backlog_with_reset(
        &self,
        event: &ServerEvent,
        reset: bool,
    ) -> StorageResult<()> {
        let payload = serde_json::to_string(&event.payload).map_err(|error| {
            StorageError::Conflict(format!("event backlog payload encode failed: {error}"))
        })?;
        let created_at = created_at_millis(&event.created_at);
        let strategy = match event.replay_strategy {
            ReplayStrategy::Always => "always",
            ReplayStrategy::CheckPending => "check_pending",
            ReplayStrategy::Never => "never",
        };
        self.with_immediate_write_transaction(|transaction| {
            if let (Some(source), Some(sequence)) = (&event.source_id, event.source_sequence) {
                let valid: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM sse_outbox WHERE source_id=?1 AND source_sequence=?2)",
                    params![source, sequence as i64], |row| row.get(0))?;
                if !valid { return Err(StorageError::NotFound("sse source".into())); }
                let next: Option<i64> = transaction.query_row(
                    "SELECT MIN(source_sequence) FROM sse_outbox WHERE committed_event_id IS NULL",
                    [], |row| row.get(0),
                )?;
                if next != Some(sequence as i64) {
                    return Err(StorageError::SseSourceOutOfOrder);
                }
            }
            if reset {
                transaction.execute("DELETE FROM event_backlog", [])?;
            }
            transaction.execute(
                "INSERT OR REPLACE INTO event_backlog
                 (id, sequence, session_id, type, payload, replay_strategy, created_at, parent_session_id, source_id, source_sequence)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    event.id,
                    event.sequence as i64,
                    event.session_id,
                    event.event_type,
                    payload,
                    strategy,
                    created_at,
                    event.parent_session_id,
                    event.source_id,
                    event.source_sequence.map(|sequence| sequence as i64),
                ],
            )?;
            if let (Some(source_id), Some(source_sequence)) = (&event.source_id, event.source_sequence) {
                let event_json = serde_json::to_string(event).map_err(|error| StorageError::Conflict(error.to_string()))?;
                transaction.execute(
                    "UPDATE sse_outbox SET committed_event_id=?1,committed_event_json=?2,committed_at=?3
                     WHERE source_id=?4 AND source_sequence=?5 AND committed_event_id IS NULL",
                    params![event.id, event_json, event.created_at, source_id, source_sequence as i64],
                )?;
            }
            Ok(())
        })
    }

    /// 回放全局游标之后的全部事件。
    pub fn replay_event_backlog_all(&self, after: Option<u64>) -> StorageResult<ReplayOutcome> {
        self.with_read_transaction(|connection| {
            let truncated = match after {
                None => false,
                Some(cursor) => !sequence_exists(connection, None, cursor)?,
            };
            let events = match after {
                None => read_rows(
                    connection,
                    "SELECT id, sequence, session_id, type, payload, replay_strategy, created_at, parent_session_id, source_id, source_sequence
                     FROM event_backlog ORDER BY sequence ASC",
                    params![],
                )?,
                Some(cursor) => read_rows(
                    connection,
                    "SELECT id, sequence, session_id, type, payload, replay_strategy, created_at, parent_session_id, source_id, source_sequence
                     FROM event_backlog WHERE sequence > ?1 ORDER BY sequence ASC",
                    params![cursor as i64],
                )?,
            };
            Ok(ReplayOutcome { events, truncated })
        })
    }

    /// 回放指定会话在游标之后的事件。
    pub fn replay_event_backlog_session(
        &self,
        session_id: &str,
        after: Option<u64>,
    ) -> StorageResult<ReplayOutcome> {
        self.with_read_transaction(|connection| {
            let truncated = match after {
                None => false,
                Some(cursor) => !sequence_exists(connection, Some(session_id), cursor)?,
            };
            let events = match after {
                None => read_rows(
                    connection,
                    "SELECT id, sequence, session_id, type, payload, replay_strategy, created_at, parent_session_id, source_id, source_sequence
                     FROM event_backlog WHERE session_id = ?1 ORDER BY sequence ASC",
                    params![session_id],
                )?,
                Some(cursor) => read_rows(
                    connection,
                    "SELECT id, sequence, session_id, type, payload, replay_strategy, created_at, parent_session_id, source_id, source_sequence
                     FROM event_backlog WHERE session_id = ?1 AND sequence > ?2
                     ORDER BY sequence ASC",
                    params![session_id, cursor as i64],
                )?,
            };
            Ok(ReplayOutcome { events, truncated })
        })
    }

    /// 当前窗口条数。
    pub fn event_backlog_count(&self) -> StorageResult<u64> {
        self.with_read_connection(|connection| {
            let count: i64 =
                connection.query_row("SELECT COUNT(*) FROM event_backlog", [], |row| row.get(0))?;
            Ok(count.max(0) as u64)
        })
    }

    /// 条数层清理：保留最新 `keep` 条，返回删除条数。
    pub fn cleanup_event_backlog_entries(&self, keep: u64) -> StorageResult<u64> {
        self.with_immediate_write_transaction(|transaction| {
            let deleted = transaction.execute(
                "DELETE FROM event_backlog WHERE id IN (
                   SELECT id FROM event_backlog ORDER BY sequence ASC
                   LIMIT MAX(0, (SELECT COUNT(*) FROM event_backlog) - ?1)
                 )",
                params![i64::try_from(keep).unwrap_or(i64::MAX)],
            )?;
            Ok(deleted as u64)
        })
    }

    /// TTL 层清理：删除 `before_millis` 之前的事件，返回删除条数。
    pub fn cleanup_event_backlog_ttl(&self, before_millis: i64) -> StorageResult<u64> {
        self.with_immediate_write_transaction(|transaction| {
            let deleted = transaction.execute(
                "DELETE FROM event_backlog WHERE sequence <= (
                   SELECT MAX(sequence) FROM event_backlog WHERE created_at < ?1
                 )",
                params![before_millis],
            )?;
            Ok(deleted as u64)
        })
    }

    /// SSE 表及其索引占用的 B-tree 页面，不包含主库其它数据或空闲页面。
    pub fn event_backlog_allocated_bytes(&self) -> StorageResult<u64> {
        self.with_read_connection(|connection| {
            let bytes: i64 = connection.query_row(
                "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat
                 WHERE name IN (SELECT name FROM sqlite_schema WHERE tbl_name = 'event_backlog')",
                [],
                |row| row.get(0),
            )?;
            Ok(bytes.max(0) as u64)
        })
    }

    /// 完整性检查：`PRAGMA integrity_check` 结果为 ok 才返回 true。
    pub fn event_backlog_integrity_ok(&self) -> StorageResult<bool> {
        self.with_connection(|connection| {
            let report: Option<String> = connection
                .query_row("PRAGMA integrity_check", [], |row| row.get(0))
                .optional()?;
            Ok(report.as_deref() == Some("ok"))
        })
    }

    /// 重建空的 `event_backlog` 表（仅本表，不触碰 Core `events` 表）。
    pub fn recreate_event_backlog(&self) -> StorageResult<()> {
        self.with_immediate_write_transaction(|transaction| {
            transaction.execute_batch(
                "DROP TABLE IF EXISTS event_backlog;
                 CREATE TABLE IF NOT EXISTS event_backlog (
                   id          TEXT PRIMARY KEY,
                   sequence    INTEGER NOT NULL,
                   session_id  TEXT,
                   parent_session_id TEXT,
                   source_id TEXT,
                   source_sequence INTEGER,
                   type        TEXT NOT NULL,
                   payload     TEXT NOT NULL,
                   replay_strategy TEXT NOT NULL DEFAULT 'always',
                   created_at  INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS idx_backlog_session ON event_backlog(session_id);
                 CREATE INDEX IF NOT EXISTS idx_backlog_created ON event_backlog(created_at);
                 CREATE INDEX IF NOT EXISTS idx_backlog_sequence ON event_backlog(sequence);
                 CREATE UNIQUE INDEX IF NOT EXISTS idx_backlog_source ON event_backlog(source_id) WHERE source_id IS NOT NULL;",
            )?;
            Ok(())
        })
    }

    /// 持久化窗口内的最大序号，供进程重启后续接全局序号。
    pub fn max_event_backlog_sequence(&self) -> StorageResult<u64> {
        self.with_read_connection(|connection| {
            // 空表时 MAX 返回 NULL 行（不是无行），用可空列类型读取。
            let max: Option<i64> =
                connection.query_row("SELECT MAX(sequence) FROM event_backlog", [], |row| {
                    row.get(0)
                })?;
            Ok(max.map(|value| value.max(0) as u64).unwrap_or(0))
        })
    }
}

fn sequence_exists(
    connection: &rusqlite::Connection,
    session_id: Option<&str>,
    sequence: u64,
) -> StorageResult<bool> {
    let exists = match session_id {
        None => connection
            .query_row(
                "SELECT 1 FROM event_backlog WHERE sequence = ?1",
                params![sequence as i64],
                |_| Ok(()),
            )
            .optional()?
            .is_some(),
        Some(session) => connection
            .query_row(
                "SELECT 1 FROM event_backlog WHERE sequence = ?1 AND session_id = ?2",
                params![sequence as i64, session],
                |_| Ok(()),
            )
            .optional()?
            .is_some(),
    };
    Ok(exists)
}

fn read_rows<P: rusqlite::Params>(
    connection: &rusqlite::Connection,
    sql: &str,
    params: P,
) -> StorageResult<Vec<ServerEvent>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map(params, |row| {
        let id: String = row.get(0)?;
        let sequence: i64 = row.get(1)?;
        let session_id: Option<String> = row.get(2)?;
        let event_type: String = row.get(3)?;
        let payload: String = row.get(4)?;
        let replay_strategy: String = row.get(5)?;
        let created_at: i64 = row.get(6)?;
        Ok(ServerEvent {
            source_id: row.get(8)?,
            source_sequence: row
                .get::<_, Option<i64>>(9)?
                .map(|sequence| sequence as u64),
            id,
            sequence: sequence.max(0) as u64,
            session_id,
            parent_session_id: row.get(7)?,
            event_type,
            payload: serde_json::from_str(&payload).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    4,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?,
            created_at: millis_to_rfc3339(created_at),
            replay_strategy: match replay_strategy.as_str() {
                "check_pending" => ReplayStrategy::CheckPending,
                "never" => ReplayStrategy::Never,
                _ => ReplayStrategy::Always,
            },
        })
    })?;
    let mut events = Vec::new();
    for row in rows {
        events.push(row?);
    }
    Ok(events)
}
