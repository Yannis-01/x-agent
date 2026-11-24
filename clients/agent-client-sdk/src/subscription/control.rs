//! WebSocket 的显式重订与运行时审批控制命令。

use super::{EventSubscription, SubscriptionConnection, WebSocketSubscription};
use crate::{
    ApprovalReceipt, ClientError, SessionSnapshot,
    approval_operator::{runtime_decision_payload, validate_runtime_receipt},
    wire::{parse_cursor, validate_snapshot},
};
use agent_contracts::{ApprovalDecision, EventCursor, RequestId, SessionId, ValidationError};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct SubscriptionSnapshot {
    pub snapshot: SessionSnapshot,
    /// 回执确认的回放起点。显式请求游标时，它可以早于或晚于快照游标。
    pub cursor: EventCursor,
}

impl EventSubscription {
    /// 在当前 WebSocket 的 Session 内重新订阅。无游标时，从回执携带的快照游标起读。
    ///
    /// 成功回执建立新的回放边界，旧队列由服务端按确认游标重放。失败回复保留原事件。
    /// 如果回执结果不确定，使用最近已交付的游标重新连接。
    pub async fn resubscribe(
        &mut self,
        request_id: &RequestId,
        cursor: Option<&EventCursor>,
    ) -> Result<SubscriptionSnapshot, ClientError> {
        if request_id.as_str().trim().is_empty() {
            return Err(ClientError::InvalidCommand(
                ValidationError::MissingRequestId,
            ));
        }
        let session = self.cursor.session_id().clone();
        if cursor.is_some_and(|cursor| cursor.session_id() != &session) {
            return Err(ClientError::Protocol(
                "subscription cursor belongs to a different Session",
            ));
        }
        let command = json!({
            "type": "subscribe",
            "payload": {
                "session_id": session.as_str(),
                "cursor": cursor.map(ToString::to_string),
                "request_id": request_id.as_str(),
            },
        });
        let socket = self.control_socket()?;
        let result = socket
            .control(
                &session,
                request_id.as_str(),
                "snapshot",
                command,
                |payload| snapshot_reply(payload, &session, cursor),
            )
            .await?;
        // 回执之前的消息属于旧回放。持久事实会由这次确认的游标起点重新发送。
        socket.clear_buffer();
        if self.cursor != result.cursor {
            self.cursor = result.cursor.clone();
            self.last_event_id = None;
        }
        // stream_sequence 在同一底层连接内递增，包括显式重订前后。
        Ok(result)
    }

    /// 通过当前 Session WebSocket 提交运行时审批，期间收到的事件留在原队列。
    ///
    /// 断线时审批结果可能已经提交，后续重试应复用原决定、请求 ID 和幂等键。
    pub async fn respond_approval(
        &mut self,
        input: &ApprovalDecision,
    ) -> Result<ApprovalReceipt, ClientError> {
        let payload = runtime_decision_payload(input)?;
        let session = self.cursor.session_id().clone();
        self.control_socket()?
            .control(
                &session,
                input.request_id.as_str(),
                "approval_resolved",
                json!({"type": "approval_decision", "payload": payload}),
                |payload| {
                    let receipt = serde_json::from_value(payload).map_err(ClientError::Decode)?;
                    validate_runtime_receipt(receipt, input.approval_id.as_str())
                },
            )
            .await
    }

    fn control_socket(&mut self) -> Result<&mut WebSocketSubscription, ClientError> {
        match &mut self.transport {
            SubscriptionConnection::WebSocket(socket) => Ok(socket),
            SubscriptionConnection::Sse(_) => Err(ClientError::Protocol(
                "this control command requires a WebSocket subscription",
            )),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotReply {
    snapshot: SessionSnapshot,
    cursor: String,
}

fn snapshot_reply(
    payload: Value,
    session: &SessionId,
    requested: Option<&EventCursor>,
) -> Result<SubscriptionSnapshot, ClientError> {
    let reply: SnapshotReply = serde_json::from_value(payload).map_err(ClientError::Decode)?;
    let snapshot = validate_snapshot(reply.snapshot, session)?;
    let cursor = parse_cursor(&reply.cursor)?;
    let expected = requested.map_or(snapshot.last_sequence, EventCursor::sequence);
    if cursor.session_id() != session || cursor.sequence() != expected {
        return Err(ClientError::Protocol(
            "snapshot reply has an unexpected subscription cursor",
        ));
    }
    Ok(SubscriptionSnapshot { snapshot, cursor })
}
