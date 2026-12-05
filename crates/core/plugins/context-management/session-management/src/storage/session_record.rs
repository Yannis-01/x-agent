//! 单个会话在主存储里的登记信息，供对外事件组装会话信息。

use crate::storage::{SqliteStore, StorageResult};
use rusqlite::{OptionalExtension, params};

/// 会话在主存储里的登记信息。
#[derive(Clone, Debug, PartialEq)]
pub struct SessionRecord {
    /// 会话所属工作区的根目录。
    pub directory: String,
    /// 会话状态，例如 `Active`、`Idle`。
    pub state: String,
    /// 创建请求里给出的标题；旧式创建没有回执，为 `None`。
    pub title: Option<String>,
    /// 创建时刻，Unix 秒。表里存的是 UTC 的 `年-月-日 时:分:秒`，这里换算成数值。
    pub created_at: f64,
    /// 最近一次更新的时刻，Unix 秒。
    pub updated_at: f64,
}

impl SqliteStore {
    /// 读取一个会话的登记信息；会话不存在时为 `None`。
    ///
    /// 这里的标题只来自创建回执。会话的显示标题还取决于元数据（自定义标题、AI 标题、首条
    /// prompt），不在这个表里。
    pub fn session_record(&self, session_id: &str) -> StorageResult<Option<SessionRecord>> {
        self.with_read_connection(|db| {
            Ok(db
                .query_row(
                    "SELECT w.root_path, s.state,
                            (SELECT r.title FROM session_create_receipts r
                              WHERE r.owner_id = w.owner_id AND r.workspace_id = s.workspace_id
                                AND r.session_id = s.session_id ORDER BY r.idempotency_key LIMIT 1),
                            CAST(strftime('%s', s.created_at) AS REAL),
                            CAST(strftime('%s', s.updated_at) AS REAL)
                     FROM sessions s JOIN workspaces w ON w.workspace_id = s.workspace_id
                     WHERE s.session_id = ?1",
                    params![session_id],
                    |row| {
                        Ok(SessionRecord {
                            directory: row.get(0)?,
                            state: row.get(1)?,
                            title: row.get(2)?,
                            created_at: row.get(3)?,
                            updated_at: row.get(4)?,
                        })
                    },
                )
                .optional()?)
        })
    }
}
