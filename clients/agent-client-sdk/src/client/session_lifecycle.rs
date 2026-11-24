//! 会话归档、恢复写命令和备份状态的公开 HTTP 入口。

use super::{Client, session_path};
use crate::{
    ClientError, PossibleEventLossWindow, SessionBackupStatus, SessionLifecycleCommand,
    SessionLifecycleReceipt,
};
use agent_contracts::{EventCursor, SessionId};
use http::Method;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct BackupStatusResponse {
    last_successful_full_backup_unix_seconds: Option<u64>,
    recoverable_cursor: Option<String>,
    current_cursor: Option<String>,
    possible_event_loss_window: Option<PossibleEventLossWindow>,
}

impl Client {
    /// 归档指定版本的会话。重试应保留原请求和幂等键。
    pub async fn archive_session(
        &self,
        session: &SessionId,
        command: &SessionLifecycleCommand,
    ) -> Result<SessionLifecycleReceipt, ClientError> {
        self.change_session(session, command, "/archive", "Archived")
            .await
    }

    /// 恢复指定版本的会话。命令的版本应来自快照或归档回执。
    pub async fn restore_session(
        &self,
        session: &SessionId,
        command: &SessionLifecycleCommand,
    ) -> Result<SessionLifecycleReceipt, ClientError> {
        self.change_session(session, command, "/restore", "Active")
            .await
    }

    /// 获取已验证备份的游标，以及可从主库持久事件核实的可能丢失时间范围。
    pub async fn session_backup_status(
        &self,
        session: &SessionId,
    ) -> Result<SessionBackupStatus, ClientError> {
        let path = session_path(session, "/backup")?;
        let response: BackupStatusResponse = self.transport.json(Method::GET, &path, None).await?;
        let recoverable_cursor = bound_cursor(session, response.recoverable_cursor)?;
        let current_cursor = bound_cursor(session, response.current_cursor)?;
        if recoverable_cursor.is_some()
            && response.last_successful_full_backup_unix_seconds.is_none()
        {
            return Err(ClientError::Protocol(
                "backup cursor has no verified backup timestamp",
            ));
        }
        if let Some(window) = response.possible_event_loss_window {
            // 与 Web 使用相同的可表示时间范围。缺任一游标时不能声称存在明确缺口。
            let uncovered = recoverable_cursor
                .as_ref()
                .zip(current_cursor.as_ref())
                .is_some_and(|(backed_up, current)| backed_up.sequence() < current.sequence());
            if !uncovered
                || window.earliest_unix_millis > window.latest_unix_millis
                || window.latest_unix_millis > 8_640_000_000_000_000
            {
                return Err(ClientError::Protocol(
                    "backup event loss window has no matching cursor gap",
                ));
            }
        }
        Ok(SessionBackupStatus {
            last_successful_full_backup_unix_seconds: response
                .last_successful_full_backup_unix_seconds,
            recoverable_cursor,
            current_cursor,
            possible_event_loss_window: response.possible_event_loss_window,
        })
    }

    async fn change_session(
        &self,
        session: &SessionId,
        command: &SessionLifecycleCommand,
        suffix: &str,
        expected_state: &str,
    ) -> Result<SessionLifecycleReceipt, ClientError> {
        command.validate().map_err(ClientError::InvalidCommand)?;
        let path = session_path(session, suffix)?;
        let receipt: SessionLifecycleReceipt = self
            .transport
            .json(
                Method::POST,
                &path,
                Some(json!({
                    "request_id": command.request_id.as_str(),
                    "idempotency_key": command.idempotency_key.as_str(),
                    "state_version": command.state_version,
                })),
            )
            .await?;
        // 回执使用写入时的版本，重复请求也返回第一次提交的结果。
        if receipt.session_id != session.as_str()
            || receipt.state != expected_state
            || Some(receipt.state_version) != command.state_version.checked_add(1)
        {
            return Err(ClientError::Protocol(
                "session lifecycle receipt does not match the command",
            ));
        }
        Ok(receipt)
    }
}

fn bound_cursor(
    session: &SessionId,
    cursor: Option<String>,
) -> Result<Option<EventCursor>, ClientError> {
    cursor
        .map(|cursor| {
            let cursor = EventCursor::parse(&cursor)
                .map_err(|_| ClientError::Protocol("invalid session backup cursor"))?;
            if cursor.session_id() != session {
                return Err(ClientError::Protocol(
                    "backup cursor belongs to another session",
                ));
            }
            Ok(cursor)
        })
        .transpose()
}
