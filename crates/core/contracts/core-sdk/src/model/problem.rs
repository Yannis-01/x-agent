//! HTTP 与 WebSocket 共用的服务错误契约。

use crate::{ClientError, SessionSnapshot, wire::validate_snapshot};
use core_contracts::{EventCursor, SessionId};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::fmt;

#[derive(Clone, Debug, Deserialize)]
#[serde(from = "WireErrorResponse")]
pub struct ProblemDetails {
    pub error_type: String,
    pub title: String,
    pub status: u16,
    pub code: String,
    pub error_code: Option<String>,
    pub detail: String,
    pub instance: Option<String>,
    pub request_id: Option<String>,
    pub retryable: bool,
    pub retry_after: Option<u64>,
    pub details: Value,
    reported_retryable: Option<bool>,
    cursor_reset: Option<Box<CursorReset>>,
}

impl ProblemDetails {
    /// 旧服务省略该字段时返回 None，调用方可保留原有的未确认回执处理。
    pub fn reported_retryable(&self) -> Option<bool> {
        self.reported_retryable
    }
}

impl ClientError {
    /// 从被拒绝的事件游标提取当前会话的新快照及回放起点，供订阅方重建投影。
    pub fn event_cursor_reset(
        &self,
        session: &SessionId,
    ) -> Option<(SessionSnapshot, EventCursor)> {
        let Self::Api(problem) = self else {
            return None;
        };
        // HTTP 错误以传输层实得状态为准。无权或已隔离的错误不提供恢复基线。
        if !matches!(
            (problem.status, problem.code.as_str()),
            (400, "validation") | (409, "conflict")
        ) {
            return None;
        }
        let reset = problem.cursor_reset.as_deref()?;
        (reset.cursor.session_id() == session)
            .then(|| (reset.snapshot.clone(), reset.cursor.clone()))
    }
}

#[derive(Clone)]
struct CursorReset {
    snapshot: SessionSnapshot,
    cursor: EventCursor,
}

impl CursorReset {
    fn decode(snapshot: Value, cursor: Value) -> Option<Self> {
        let fields = snapshot.as_object()?;
        // 内联提示遵循完整的快照契约。旧版独立快照继续容许省略可空字段。
        if !["snapshot_id", "snapshot_json", "schema_version"]
            .into_iter()
            .all(|name| fields.contains_key(name))
        {
            return None;
        }
        let cursor = EventCursor::parse(cursor.as_str()?).ok()?;
        let snapshot =
            validate_snapshot(serde_json::from_value(snapshot).ok()?, cursor.session_id()).ok()?;
        if cursor.sequence() != snapshot.last_sequence
            || !matches!(snapshot.state.as_str(), "Active" | "Idle" | "Archived")
            || snapshot.snapshot_json.as_deref().is_some_and(|body| {
                !serde_json::from_str::<Value>(body).is_ok_and(|value| value.is_object())
            })
        {
            return None;
        }
        Some(Self { snapshot, cursor })
    }
}

impl fmt::Debug for CursorReset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 通用错误日志不输出嵌入快照、会话标识或游标。
        formatter
            .debug_struct("CursorReset")
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WireErrorResponse {
    Problem(WireProblem),
    Envelope { error: WireProblem },
}

impl From<WireErrorResponse> for ProblemDetails {
    fn from(wire: WireErrorResponse) -> Self {
        match wire {
            WireErrorResponse::Problem(problem)
            | WireErrorResponse::Envelope { error: problem } => problem.into(),
        }
    }
}

#[derive(Deserialize)]
struct WireProblem {
    #[serde(rename = "type", default)]
    error_type: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    status: u16,
    code: String,
    error_code: Option<String>,
    detail: Option<String>,
    message: Option<String>,
    instance: Option<String>,
    request_id: Option<String>,
    #[serde(default, deserialize_with = "present_retryable")]
    retryable: Option<bool>,
    retry_after: Option<u64>,
    #[serde(default)]
    details: Value,
    // 先保存原始值，类型不合法的扩展不应阻止读取原有错误码。
    snapshot: Option<Value>,
    cursor: Option<Value>,
}

fn present_retryable<'de, D: Deserializer<'de>>(input: D) -> Result<Option<bool>, D::Error> {
    // 字段出现时只接受布尔值，沿用原有协议校验边界。
    bool::deserialize(input).map(Some)
}

impl From<WireProblem> for ProblemDetails {
    fn from(wire: WireProblem) -> Self {
        let cursor_reset = if matches!(wire.code.as_str(), "validation" | "conflict") {
            wire.snapshot
                .zip(wire.cursor)
                .and_then(|(snapshot, cursor)| CursorReset::decode(snapshot, cursor))
                .map(Box::new)
        } else {
            None
        };
        Self {
            error_type: wire.error_type,
            title: wire.title,
            status: wire.status,
            code: wire.code,
            error_code: wire.error_code,
            detail: wire.detail.or(wire.message).unwrap_or_default(),
            instance: wire.instance,
            request_id: wire.request_id,
            retryable: wire.retryable.unwrap_or_default(),
            reported_retryable: wire.retryable,
            retry_after: wire.retry_after,
            details: wire.details,
            cursor_reset,
        }
    }
}

impl std::fmt::Display for ProblemDetails {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "HTTP {} {}: {}",
            self.status, self.code, self.detail
        )
    }
}
