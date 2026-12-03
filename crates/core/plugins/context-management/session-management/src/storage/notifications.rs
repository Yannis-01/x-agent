//! 通知收件箱只投影固定分类与资源标识，不返回领域事件正文。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use crate::storage::{attachment_gc::is_file_digest, plugin_revocations::EMERGENCY_EVENT_PREFIX};
use rusqlite::params;
use sdk_integration_contracts::{NotificationInbox, NotificationStoreError};
use sha2::{Digest, Sha256};

mod acknowledge;
mod backup;
mod publication;
mod security;
pub use backup::BackupNotice;
pub(crate) use publication::{publish_committed_notice, publish_session_notice};
pub use sdk_integration_contracts::{
    InboxNotification, NotificationAckReceipt, OwnerNotificationAck,
};
pub(crate) use security::publish_device_revocation;

impl NotificationInbox for SqliteStore {
    fn check_health(&self) -> Result<(), NotificationStoreError> {
        if self.runtime_fault().is_some() {
            return Err(NotificationStoreError::Unavailable);
        }
        Ok(())
    }

    fn list(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<InboxNotification>, NotificationStoreError> {
        self.list_owner_notifications(owner, after, limit)
            .map_err(store_error)
    }

    fn acknowledge(
        &self,
        command: OwnerNotificationAck<'_>,
    ) -> Result<NotificationAckReceipt, NotificationStoreError> {
        self.ack_owner_notification(command).map_err(store_error)
    }
}

fn store_error(error: StorageError) -> NotificationStoreError {
    match error {
        StorageError::NotFound(_) => NotificationStoreError::NotFound,
        StorageError::Conflict(_) | StorageError::DuplicateIdempotency => {
            NotificationStoreError::Conflict
        }
        _ => NotificationStoreError::Unavailable,
    }
}

impl SqliteStore {
    pub fn list_owner_notifications(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> StorageResult<Vec<InboxNotification>> {
        if !valid_id(owner)
            || after.is_some_and(|value| !valid_id(value))
            || !(1..=101).contains(&limit)
        {
            return Err(conflict());
        }
        self.with_read_connection(|db| {
            // 用已提交且归属一致的审计事实选择固定文案，避免将设备和凭据详情返回给客户端。
            let mut statement = db.prepare_cached(
                "SELECT n.notification_id,n.event_id,n.session_id,n.turn_id,n.category,n.state,
                        n.created_at,n.resource_version,
                        n.category='security' AND EXISTS (
                            SELECT 1 FROM audit_records a
                            WHERE a.audit_id=n.event_id AND a.subject_id=n.subject_id
                              AND a.action='device.revoke' AND a.decision='revoked'
                              AND unixepoch(a.occurred_at)=n.resource_version
                        ) AS device_revoked
                 FROM notification_inbox n
                 WHERE n.subject_id=?1 AND n.state='pending' AND n.current_resource=1
                   AND n.notification_id>?2 COLLATE BINARY
                 ORDER BY n.notification_id COLLATE BINARY LIMIT ?3",
            )?;
            let rows =
                statement.query_map(params![owner, after.unwrap_or_default(), limit], |row| {
                    let category: String = row.get(4)?;
                    let event_id: String = row.get(1)?;
                    // 应急事件标识由撤销事务生成，与短期审计行的保留相互独立。
                    let emergency = owner == "local-user"
                        && event_id
                            .strip_prefix(EMERGENCY_EVENT_PREFIX)
                            .is_some_and(is_file_digest);
                    let (severity, title, suggested_action) =
                        labels(&category, emergency, row.get(8)?);
                    Ok(InboxNotification {
                        notification_id: row.get(0)?,
                        event_id,
                        session_id: row.get(2)?,
                        turn_id: row.get(3)?,
                        category,
                        state: row.get(5)?,
                        occurred_at: row.get(6)?,
                        resource_version: row.get(7)?,
                        severity,
                        title,
                        suggested_action,
                    })
                })?;
            rows.collect::<Result<_, _>>().map_err(Into::into)
        })
    }
}

fn labels(
    category: &str,
    emergency: bool,
    device_revoked: bool,
) -> (&'static str, &'static str, &'static str) {
    match category {
        "approval" => ("warning", "操作等待审批", "在会话中检查审批详情"),
        "turn_failure" => ("error", "会话任务失败或待对账", "在会话中检查任务状态"),
        "plugin_failure" => ("error", "插件操作失败", "查看插件状态"),
        "session_deleted" => ("warning", "会话已删除", "核对删除结果"),
        "plugin_upgrade" | "plugin_rollback" | "plugin_disable" => {
            ("warning", "插件活动版本已变更", "查看插件状态")
        }
        "backup_failure" => ("error", "本机备份失败", "查看备份状态"),
        "maintenance" => ("warning", "服务进入维护状态", "查看服务状态"),
        "security" if emergency => (
            "p0",
            "签名插件版本已紧急撤销",
            "受影响版本已停止接纳调用。检查插件状态和未确认的调用结果。",
        ),
        "security" if device_revoked => (
            "error",
            "本机设备已撤销",
            "检查受影响设备的连接。其令牌和未兑换连接码已停用。",
        ),
        "security" => ("error", "需要检查安全事件", "查看安全审计"),
        _ => ("warning", "本机服务通知", "查看状态面板"),
    }
}

fn valid_id(value: &str) -> bool {
    value.len() <= 512 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn fingerprint(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

fn conflict() -> StorageError {
    StorageError::Conflict("notification event or resource version does not match".into())
}
