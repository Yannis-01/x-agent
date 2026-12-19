//! 会话 FIFO 的恢复边界。日志只记阻挡条件，不在重启时猜测命令的执行结果。
use super::{Error, Journal, SessionId, unavailable};
use rusqlite::{Connection, params};
use session_state_contracts::{QueueRecoveryApi, StateError, StateResult};

/// 新表独立于原始 payload，恢复时仍能逐字段比较旧请求。
pub(super) fn install(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS queue_inputs(
            session TEXT NOT NULL, submission TEXT NOT NULL, attempt INTEGER NOT NULL,
            internal INTEGER NOT NULL, PRIMARY KEY(session,submission,attempt));
         CREATE TRIGGER IF NOT EXISTS queue_input_finished AFTER UPDATE OF phase ON inputs
            WHEN NEW.phase IN ('finished','cancelled')
            BEGIN DELETE FROM queue_inputs WHERE session=NEW.session AND submission=NEW.submission; END;
         CREATE TABLE IF NOT EXISTS queue_commands(
            seq INTEGER PRIMARY KEY AUTOINCREMENT, session TEXT NOT NULL, work TEXT NOT NULL,
            boot TEXT NOT NULL, digest BLOB NOT NULL, phase TEXT NOT NULL, operation TEXT,
            UNIQUE(session,work));
         CREATE VIEW IF NOT EXISTS queue_blockers AS
            SELECT session, 'unresolved command' AS reason FROM queue_commands
            UNION
            SELECT q.session, 'unverified queue input' AS reason FROM queue_inputs q
            JOIN inputs i USING(session,submission,attempt)
            WHERE i.phase NOT IN ('finished','cancelled');"
    )
}

/// 在受理事务中记录 FIFO 所有权，不改变原始请求及恢复凭据。
pub(super) fn record_input(
    db: &Connection,
    session: &str,
    sub: &str,
    attempt: u64,
) -> Result<(), Error> {
    if let Some(internal) = session_state_contracts::queue_admission() {
        db.execute(
            "INSERT OR IGNORE INTO queue_inputs(session,submission,attempt,internal) VALUES(?,?,?,?)",
            params![session, sub, attempt, internal],
        ).map_err(unavailable)?;
    }
    Ok(())
}

/// 旧进程的未决命令会阻止直接 claim 和后台自动恢复。
pub(super) fn blocked(db: &Connection, session: &str) -> Result<bool, Error> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM queue_blockers WHERE session=?)",
        [session],
        |row| row.get(0),
    )
    .map_err(unavailable)
}

impl QueueRecoveryApi for Journal {
    /// 在对外开放新请求前读取仍有恢复风险的会话。
    fn blocked_sessions(&self) -> StateResult<Vec<SessionId>> {
        self.transaction(|db| {
            let mut query = db
                .prepare("SELECT DISTINCT session FROM queue_blockers")
                .map_err(unavailable)?;
            query
                .query_map([], |row| row.get::<_, String>(0).map(SessionId::from))
                .map_err(unavailable)?
                .collect::<Result<_, _>>()
                .map_err(unavailable)
        })
        .map_err(|_| StateError::Unavailable)
    }

    /// 写入命令摘要及受理序号；不持久化原始指令或凭证。
    fn register_command(&self, sid: &SessionId, id: &str, intent: &str) -> StateResult<()> {
        // Compact 已按业务字段规范化并计算 SHA-256；持久化同一份摘要用于对账。
        self.transaction(|db| {
            db.execute(
                "INSERT INTO queue_commands(session,work,boot,digest,phase) VALUES(?,?,?,?,'pending')",
                params![sid.as_str(), id, self.boot, intent.as_bytes()],
            ).map_err(unavailable)?;
            Ok(())
        }).map_err(|_| StateError::Unavailable)
    }

    /// 本次压缩启动前绑定唯一操作号，不接受跨进程重试。
    fn start_command(&self, sid: &SessionId, id: &str, operation: &str) -> StateResult<()> {
        self.transaction(|db| {
            let changed = db
                .execute(
                    "UPDATE queue_commands SET phase='running', operation=?
                 WHERE session=? AND work=? AND boot=? AND phase='pending'",
                    params![operation, sid.as_str(), id, self.boot],
                )
                .map_err(unavailable)?;
            if changed != 1 {
                return Err(Error::StaleAttempt);
            }
            Ok(())
        })
        .map_err(|_| StateError::Unavailable)
    }

    /// 只清理本次启动签发的对应命令；重复清理不会误删下一项。
    fn finish_command(&self, sid: &SessionId, id: &str) -> StateResult<()> {
        self.transaction(|db| {
            db.execute(
                "DELETE FROM queue_commands WHERE session=? AND work=? AND boot=?",
                params![sid.as_str(), id, self.boot],
            )
            .map_err(unavailable)?;
            Ok(())
        })
        .map_err(|_| StateError::Unavailable)
    }
}
