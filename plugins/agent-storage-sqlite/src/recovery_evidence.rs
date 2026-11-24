//! 在同一 SQLite 读事务中读取恢复扫描及调用账本的有限证据。

use crate::{RecoveryReport, SqliteStore, StorageResult, recovery::scan_connection};

pub struct RecoveryEvidence {
    pub report: RecoveryReport,
    pub unknown_side_effects: usize,
    pub unknown_side_effects_by_session: Vec<(String, usize)>,
}

impl SqliteStore {
    /// 未知副作用以持久调用结果为准，终端 Turn 状态本身不证明调用结果。
    pub fn scan_recovery_evidence(&self, schema: &str) -> StorageResult<RecoveryEvidence> {
        self.with_read_transaction(|db| {
            let report = scan_connection(db, schema)?;
            let mut statement = db.prepare(
                "SELECT t.session_id, COUNT(*) FROM invocations i
                 LEFT JOIN turns t ON t.turn_id = i.turn_id
                 WHERE i.side_effect_state = 'OutcomeUnknown'
                 GROUP BY t.session_id",
            )?;
            let counts = statement.query_map([], |row| {
                Ok((row.get::<_, Option<String>>(0)?, row.get::<_, usize>(1)?))
            })?;
            let mut unknown_side_effects = 0;
            let mut unknown_side_effects_by_session = Vec::new();
            for group in counts {
                let (session, count) = group?;
                // 外键损坏时，无法归属的调用只计入全局数量。
                unknown_side_effects += count;
                if let Some(session) = session {
                    unknown_side_effects_by_session.push((session, count));
                }
            }
            Ok(RecoveryEvidence {
                report,
                unknown_side_effects,
                unknown_side_effects_by_session,
            })
        })
    }
}
