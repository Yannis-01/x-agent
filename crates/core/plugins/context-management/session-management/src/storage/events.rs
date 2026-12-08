//! 持久事件追加、分页读取和事件游标。

#![allow(clippy::too_many_arguments)]

use super::*;
use rusqlite::{OptionalExtension, params};

mod backup_position;
pub use backup_position::{BackupEventPosition, UncoveredEventTimes};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_storage";

/// 一次观测最多读取的会话提交头数量。
pub const MAX_EVENT_HEAD_BATCH: usize = 128;

thread_local! {
    /// 事务级待发事实：事务提交成功后 emit，回滚即丢弃（不产生幻影通知）。
    static PENDING_FACTS: std::cell::RefCell<Vec<core_contracts::sse_event::SessionFact>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

type FactEmitter = Arc<dyn Fn(&core_contracts::sse_event::SessionFact) + Send + Sync>;

/// 共享同一存储实例的克隆使用同一个事务提交通知出口。
#[derive(Clone, Default)]
pub(super) struct FactDelivery(Arc<std::sync::RwLock<Option<FactEmitter>>>);

impl SqliteStore {
    /// 为此存储实例绑定会话事实发射器。
    pub fn set_fact_emitter(&self, emitter: FactEmitter) {
        *self
            .fact_delivery
            .0
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(emitter);
    }
}

/// 记入事务级待发队列；由存储写事务的提交点决定 emit 或丢弃。
pub(crate) fn stage_session_fact(fact: core_contracts::sse_event::SessionFact) {
    PENDING_FACTS.with(|facts| facts.borrow_mut().push(fact));
}

/// 事务收尾：提交成功 emit 全部待发事实，失败丢弃。emit 在写事务包装器内、
/// 连接锁仍持有时进行——会话事实的监听器不得回查存储。
impl FactDelivery {
    pub(super) fn settle(&self, committed: bool) {
        let facts = PENDING_FACTS.with(|facts| std::mem::take(&mut *facts.borrow_mut()));
        if !committed || facts.is_empty() {
            return;
        }
        let dropped = facts.len();
        let emitter = self
            .0
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(emitter) = emitter {
            for fact in facts {
                emitter(&fact);
            }
        } else {
            // 事实已从队列取出；未绑定发射器时只能丢弃，这里只记已有条数。
            tracing::debug!(
                target: LOG_TARGET,
                facts = dropped,
                "session_facts_dropped_without_emitter"
            );
        }
    }
}

impl SqliteStore {
    pub fn append_event(
        &self,
        event_id: &str,
        session_id: &str,
        turn_id: Option<&str>,
        event_type: &str,
        event_version: i64,
        payload_json: Option<&str>,
        payload_digest: &str,
        payload_reference: Option<&str>,
        occurred_at: &str,
    ) -> StorageResult<EventPosition> {
        // 先获取写锁，再读取会话事件序号，避免升级读事务时绕过有限的锁等待。
        let sequence = self.with_immediate_write_transaction(|transaction| {
            append_event_to(
                transaction,
                event_id,
                session_id,
                turn_id,
                event_type,
                event_version,
                payload_json,
                payload_digest,
                payload_reference,
                occurred_at,
            )
        })?;
        Ok(EventPosition {
            session_id: session_id.to_owned(),
            sequence,
            event_id: event_id.to_owned(),
        })
    }

    /// 返回已提交的尾部位置。未找到 Session 返回 None，空日志的位置为 0。
    pub fn event_head(&self, session_id: &str) -> StorageResult<Option<i64>> {
        self.with_read_connection(|connection| read_event_head(connection, session_id))
    }

    /// 在一个只读快照中按输入顺序返回每个 Session 的提交头。
    pub fn event_heads(&self, session_ids: &[impl AsRef<str>]) -> StorageResult<Vec<Option<i64>>> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        if session_ids.len() > MAX_EVENT_HEAD_BATCH {
            return Err(StorageError::Conflict(
                "event head batch exceeds the limit".into(),
            ));
        }
        // 复用单 Session 读取语义，物理尾部缺失也不能降低已提交高水。
        self.with_read_transaction(|transaction| {
            session_ids
                .iter()
                .map(|id| read_event_head(transaction, id.as_ref()))
                .collect()
        })
    }

    /// 校验非零游标是否仍指向已经提交的事件。
    pub fn event_position_exists(&self, session_id: &str, sequence: i64) -> StorageResult<bool> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE session_id = ?1 AND sequence = ?2)",
                params![session_id, sequence],
                |row| row.get(0),
            )?)
        })
    }

    pub fn read_events(
        &self,
        session_id: &str,
        after_sequence: i64,
        limit: i64,
    ) -> StorageResult<Vec<EventRecord>> {
        self.with_read_connection(|connection| {
            read_event_page(connection, session_id, after_sequence, limit)
        })
    }

    pub fn save_cursor(
        &self,
        cursor_id: &str,
        session_id: &str,
        durable_sequence: i64,
        snapshot_id: Option<&str>,
        issued_at: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|connection| {
            connection.execute(
                "INSERT INTO event_cursors(cursor_id, session_id, durable_sequence, snapshot_id, issued_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![cursor_id, session_id, durable_sequence, snapshot_id, issued_at],
            )?;
            Ok(())
        })
    }

    pub fn latest_cursor(&self, session_id: &str) -> StorageResult<Option<Cursor>> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT session_id, durable_sequence FROM event_cursors WHERE session_id = ?1 ORDER BY durable_sequence DESC LIMIT 1",
                params![session_id],
                |row| Ok(Cursor { session_id: row.get(0)?, durable_sequence: row.get(1)? }),
            ).optional()?)
        })
    }

    pub fn session_exists(&self, session_id: &str) -> StorageResult<bool> {
        self.with_read_connection(|connection| {
            let exists: i64 = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE session_id = ?1)",
                params![session_id],
                |row| row.get(0),
            )?;
            Ok(exists != 0)
        })
    }

    /// 读取会话目录，供事件通道填写路由字段。
    pub fn session_directory(&self, session_id: &str) -> StorageResult<Option<String>> {
        self.with_read_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT w.root_path FROM sessions s JOIN workspaces w USING(workspace_id)
                     WHERE s.session_id=?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?)
        })
    }

    /// 校验闭合的 Session 或 Turn 路径绑定，供本机设备的资源授权使用。
    pub fn owns_session(&self, owner: &str, session: &str) -> StorageResult<bool> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions s JOIN workspaces w USING(workspace_id)
                 WHERE s.session_id = ?1 AND w.owner_id = ?2)",
                params![session, owner],
                |row| row.get(0),
            )?)
        })
    }

    pub fn owns_turn(&self, owner: &str, turn: &str) -> StorageResult<bool> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM turns t JOIN sessions s USING(session_id)
                 JOIN workspaces w USING(workspace_id) WHERE t.turn_id = ?1 AND w.owner_id = ?2)",
                params![turn, owner],
                |row| row.get(0),
            )?)
        })
    }

    pub fn list_session_ids(&self) -> StorageResult<Vec<String>> {
        self.with_read_connection(|connection| {
            let mut statement =
                connection.prepare("SELECT session_id FROM sessions ORDER BY session_id")?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }
}

fn read_event_head(
    connection: &rusqlite::Connection,
    session_id: &str,
) -> StorageResult<Option<i64>> {
    let actual: Option<i64> = connection
        .query_row(
            "SELECT COALESCE((SELECT MAX(sequence) FROM events WHERE session_id = ?1 AND typeof(sequence)='integer'), 0)
             FROM sessions WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(actual) = actual
        && let Some(watermark) =
            crate::storage::session_recovery::committed_watermark(connection, session_id)?
    {
        return Ok(Some(actual.max(watermark)));
    }
    Ok(actual)
}

pub(super) fn read_event_page(
    connection: &rusqlite::Connection,
    session_id: &str,
    after: i64,
    limit: i64,
) -> StorageResult<Vec<EventRecord>> {
    let mut statement = connection.prepare(
        "SELECT event_id, session_id, turn_id, sequence, event_type, event_version, payload_json,
                payload_digest, payload_reference, occurred_at
         FROM events WHERE session_id = ?1 AND sequence > ?2 ORDER BY sequence LIMIT ?3",
    )?;
    let rows = statement.query_map(params![session_id, after, limit], |row| {
        Ok(EventRecord {
            event_id: row.get(0)?,
            session_id: row.get(1)?,
            turn_id: row.get(2)?,
            sequence: row.get(3)?,
            event_type: row.get(4)?,
            event_version: row.get(5)?,
            payload_json: row.get(6)?,
            payload_digest: row.get(7)?,
            payload_reference: row.get(8)?,
            occurred_at: row.get(9)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// 在调用方事务内分配并写入事件序号，使领域变更和对应事实一同提交。
pub(crate) fn append_event_to(
    transaction: &rusqlite::Transaction<'_>,
    event_id: &str,
    session_id: &str,
    turn_id: Option<&str>,
    event_type: &str,
    event_version: i64,
    payload_json: Option<&str>,
    payload_digest: &str,
    payload_reference: Option<&str>,
    occurred_at: &str,
) -> StorageResult<i64> {
    crate::storage::session_recovery::require_session_writable(transaction, session_id)?;
    let current: i64 = transaction.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE session_id = ?1 AND typeof(sequence)='integer'",
        params![session_id],
        |row| row.get(0),
    )?;
    // 删除日志尾部不能降低独立高水或让下一条领域事实占用丢失的位置。
    if crate::storage::session_recovery::committed_watermark(transaction, session_id)?
        != Some(current)
    {
        return Err(StorageError::Recovery(
            "Session event high-water mismatch".into(),
        ));
    }
    let sequence = current
        .checked_add(1)
        .ok_or_else(|| StorageError::Conflict("event sequence exhausted".into()))?;
    transaction.execute(
        "INSERT INTO events(event_id, session_id, turn_id, sequence, event_type, event_version, payload_json, payload_digest, payload_reference, occurred_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![event_id, session_id, turn_id, sequence, event_type, event_version, payload_json, payload_digest, payload_reference, occurred_at],
    )?;
    crate::storage::notifications::publish_session_notice(
        transaction,
        event_id,
        session_id,
        turn_id,
        event_type,
        event_version,
    )?;
    // 出口兼容契约（不可裁剪）：`eventType`（原始事实类型）与 `payload`（原始
    // 事件负载原样透传）是 SDK 转换层重建旧事件分类学与逐类型属性的唯一原料。
    // wire 上的折叠类型（delivery_type）只是展示分类，二者必须始终随帧携带。
    let payload = serde_json::json!({
        "eventID": event_id, "sessionID": session_id, "turnID": turn_id,
        "eventType": event_type, "eventVersion": event_version, "sessionSequence": sequence,
        "payload": payload_json.and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok()), "payloadPresent": payload_json.is_some(),
        "payloadJSON": payload_json,
        "payloadReference": payload_reference, "payloadDigest": payload_digest, "occurredAt": occurred_at,
    });
    // 事实通告经事务级待发队列：路由在事务内捕获（会话行仍在库；删除类事务在
    // DELETE 前经过本函数），提交成功后由存储层 emit 领域事件，回滚即丢弃。
    if let Some(directory) = super::event_delivery::capture_directory(transaction, session_id)? {
        stage_session_fact(core_contracts::sse_event::SessionFact {
            session_id: session_id.to_owned(),
            turn_id: turn_id.map(str::to_owned),
            parent_session_id: None,
            directory: Some(directory),
            fact: event_type.to_owned(),
            payload,
        });
    }
    Ok(sequence)
}
