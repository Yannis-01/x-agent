//! 确认只修改通知账本，同时保存幂等回执和审计。

use super::{SqliteStore, StorageError, StorageResult, conflict, fingerprint, valid_id};
use rusqlite::{OptionalExtension, params};
use sdk_integration_contracts::{NotificationAckReceipt, OwnerNotificationAck};
use sha2::{Digest, Sha256};

impl SqliteStore {
    pub fn ack_owner_notification(
        &self,
        input: OwnerNotificationAck<'_>,
    ) -> StorageResult<NotificationAckReceipt> {
        if input.resource_version < 0
            || [
                input.notification_id,
                input.event_id,
                input.subject_id,
                input.request_id,
                input.idempotency_key,
            ]
            .into_iter()
            .any(|field| !valid_id(field))
            || input.device_id.is_some_and(|device| !valid_id(device))
        {
            return Err(conflict());
        }
        self.with_durable_transaction(|tx| {
            let row = tx.query_row(
                "SELECT event_id,resource_version,state,current_resource,session_id,turn_id
                 FROM notification_inbox WHERE notification_id=?1 AND subject_id=?2
                   AND (?3 IS NULL OR EXISTS (SELECT 1 FROM devices
                       WHERE device_id=?3 AND owner_id=?2 AND revoked_at IS NULL))",
                params![input.notification_id,input.subject_id,input.device_id],
                |row| Ok((
                    row.get::<_, String>(0)?,row.get::<_, i64>(1)?,row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,row.get::<_, Option<String>>(4)?,row.get::<_, Option<String>>(5)?,
                )),
            ).optional()?.ok_or_else(|| StorageError::NotFound("notification".into()))?;
            let (event, version, status, current, session, turn) = row;
            if event != input.event_id || version != input.resource_version {
                return Err(conflict());
            }
            let key = fingerprint(&[input.idempotency_key]);
            let other: Option<String> = tx.query_row(
                "SELECT notification_id FROM notification_acknowledgements
                 WHERE subject_id=?1 AND idempotency_digest=?2",
                params![input.subject_id,key], |row| row.get(0),
            ).optional()?;
            if other.is_some_and(|other| other != input.notification_id) {
                return Err(StorageError::DuplicateIdempotency);
            }
            let saved: Option<String> = tx.query_row(
                "SELECT acknowledged_at FROM notification_acknowledgements
                 WHERE subject_id=?1 AND notification_id=?2",
                params![input.subject_id,input.notification_id], |row| row.get(0),
            ).optional()?;
            let receipt = |acknowledged_at| NotificationAckReceipt {
                notification_id: input.notification_id.into(), event_id: input.event_id.into(),
                state:"acknowledged", resource_version: version, acknowledged_at,
            };
            if let Some(saved) = saved {
                return Ok(receipt(saved));
            }
            if status != "pending" || !current {
                return Err(conflict());
            }
            let now: String = tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| row.get(0))?;
            if tx.execute(
                "INSERT INTO notification_acknowledgements(notification_id,subject_id,device_id,acknowledged_at,idempotency_digest)
                 VALUES(?1,?2,?3,?4,?5)",
                params![input.notification_id,input.subject_id,input.device_id,now,key],
            )? != 1 || tx.execute(
                "UPDATE notifications SET state='acknowledged' WHERE notification_id=?1 AND state='pending'",
                [input.notification_id],
            )? != 1 {
                return Err(conflict());
            }
            let audit_id = format!("notification-ack:{}", fingerprint(&[input.subject_id,input.event_id]));
            let detail = fingerprint(&[input.event_id,&version.to_string()]);
            if tx.execute(
                "INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,device_id,
                    session_id,turn_id,action,resource,decision,details_digest,retention_until)
                 VALUES(?1,?2,?3,?3,?4,?5,?6,?7,'notification.acknowledge',?8,'acknowledged',?9,
                    strftime('%Y-%m-%dT%H:%M:%fZ',?2,'+90 days'))",
                params![audit_id,now,input.request_id,input.subject_id,input.device_id,session,turn,input.event_id,detail],
            )? != 1 {
                return Err(conflict());
            }
            if let Some(session) = &session {
                let payload = serde_json::json!({
                    "notification_id": input.notification_id, "event_id":input.event_id,
                    "resource_version": version,
                }).to_string();
                crate::storage::events::append_event_to(tx, &audit_id, session, turn.as_deref(),
                    "NotificationAcknowledged", 1, Some(&payload),
                    &format!("{:x}", Sha256::digest(payload.as_bytes())), None, &now)?;
            }
            Ok(receipt(now))
        })
    }
}
