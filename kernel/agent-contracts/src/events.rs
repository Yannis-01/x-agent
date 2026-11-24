//! 持久事件、实时事件和事件游标。

use super::{Cursor, EventId, SessionId, TurnId};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Durability {
    Durable,
    Transient,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventEnvelope {
    pub event_id: EventId,
    pub event_type: String,
    pub event_version: u32,
    pub durability: Durability,
    pub session_id: SessionId,
    pub turn_id: Option<TurnId>,
    pub sequence: Option<i64>,
    pub stream_sequence: Option<i64>,
    pub cursor: Option<Cursor>,
    pub payload: String,
}

impl EventEnvelope {
    /// 使用 Session 序号和游标创建持久事件。
    pub fn durable(
        event_id: EventId,
        session_id: SessionId,
        event_type: impl Into<String>,
        event_version: u32,
        sequence: i64,
        cursor: Cursor,
        payload: String,
    ) -> Self {
        Self {
            event_id,
            event_type: event_type.into(),
            event_version,
            durability: Durability::Durable,
            session_id,
            turn_id: None,
            sequence: Some(sequence),
            stream_sequence: None,
            cursor: Some(cursor),
            payload,
        }
    }
    pub fn transient(
        event_id: EventId,
        session_id: SessionId,
        event_type: impl Into<String>,
        event_version: u32,
        stream_sequence: i64,
        payload: String,
    ) -> Self {
        // 临时进度只属于当前连接，不能消耗持久 Session 序号。
        Self {
            event_id,
            event_type: event_type.into(),
            event_version,
            durability: Durability::Transient,
            session_id,
            turn_id: None,
            sequence: None,
            stream_sequence: Some(stream_sequence),
            cursor: None,
            payload,
        }
    }
    pub fn with_turn(mut self, turn_id: TurnId) -> Self {
        self.turn_id = Some(turn_id);
        self
    }
}

/// 绑定单个 Session 的持久事件位置。线上格式为 `session_id:sequence`。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventCursor {
    session_id: SessionId,
    sequence: i64,
}

impl EventCursor {
    /// 创建游标时拒绝空 Session 或负数序号，避免把无效位置传给存储层。
    pub fn new(session_id: SessionId, sequence: i64) -> Result<Self, EventCursorError> {
        if session_id.is_empty() {
            return Err(EventCursorError::MissingSessionId);
        }
        if sequence < 0 {
            return Err(EventCursorError::InvalidSequence);
        }
        Ok(Self {
            session_id,
            sequence,
        })
    }

    /// 解析 HTTP、SSE 或 WebSocket 使用的字符串游标。
    pub fn parse(value: &str) -> Result<Self, EventCursorError> {
        let Some((session_id, sequence)) = value.split_once(':') else {
            return Err(EventCursorError::MissingSessionId);
        };
        let sequence = sequence
            .parse::<i64>()
            .map_err(|_| EventCursorError::InvalidSequence)?;
        Self::new(SessionId::from(session_id), sequence)
    }

    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    pub fn sequence(&self) -> i64 {
        self.sequence
    }

    pub fn to_cursor(&self) -> Cursor {
        Cursor::from(format!("{}:{}", self.session_id, self.sequence))
    }
}

impl fmt::Display for EventCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.session_id, self.sequence)
    }
}

/// 游标字符串无法表示合法的 Session 事件位置。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventCursorError {
    MissingSessionId,
    InvalidSequence,
}

impl fmt::Display for EventCursorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSessionId => f.write_str("event cursor is missing a session id"),
            Self::InvalidSequence => f.write_str("event cursor has an invalid sequence"),
        }
    }
}

impl std::error::Error for EventCursorError {}

pub const DEFAULT_EVENT_PAGE_SIZE: usize = 100;
pub const MAX_EVENT_PAGE_SIZE: usize = 1_000;

/// 事件读取请求的分页约束，游标存在时必须属于同一个 Session。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventPageRequest {
    pub session_id: SessionId,
    pub cursor: Option<Cursor>,
    pub limit: usize,
}

impl EventPageRequest {
    pub fn first(session_id: SessionId) -> Self {
        Self {
            session_id,
            cursor: None,
            limit: DEFAULT_EVENT_PAGE_SIZE,
        }
    }

    pub fn new(
        session_id: SessionId,
        cursor: Option<Cursor>,
        limit: usize,
    ) -> Result<Self, EventPageError> {
        if session_id.is_empty() || !(1..=MAX_EVENT_PAGE_SIZE).contains(&limit) {
            return Err(EventPageError::InvalidLimit);
        }
        if let Some(cursor_value) = &cursor {
            let parsed = EventCursor::parse(cursor_value.as_str())
                .map_err(|_| EventPageError::InvalidCursor)?;
            if parsed.session_id() != &session_id {
                return Err(EventPageError::CursorSessionMismatch);
            }
        }
        Ok(Self {
            session_id,
            cursor,
            limit,
        })
    }

    pub fn cursor(&self) -> Option<&Cursor> {
        self.cursor.as_ref()
    }

    pub fn limit(&self) -> usize {
        self.limit
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventPageError {
    InvalidLimit,
    InvalidCursor,
    CursorSessionMismatch,
}

impl fmt::Display for EventPageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLimit => f.write_str("event page limit is outside the supported range"),
            Self::InvalidCursor => f.write_str("event page cursor is invalid"),
            Self::CursorSessionMismatch => f.write_str("event cursor belongs to another session"),
        }
    }
}

impl std::error::Error for EventPageError {}

/// 一页持久事件及其续订信息。批次内事件必须属于同一 Session 且按序排列。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventBatch {
    pub session_id: SessionId,
    pub events: Vec<EventEnvelope>,
    pub next_cursor: Option<Cursor>,
    pub has_more: bool,
}

impl EventBatch {
    pub fn new(
        session_id: SessionId,
        events: Vec<EventEnvelope>,
        next_cursor: Option<Cursor>,
        has_more: bool,
    ) -> Result<Self, EventBatchError> {
        if session_id.is_empty() {
            return Err(EventBatchError::MissingSessionId);
        }
        let mut previous_sequence = None;
        for event in &events {
            if event.session_id != session_id {
                return Err(EventBatchError::SessionMismatch);
            }
            if event.durability != Durability::Durable {
                return Err(EventBatchError::TransientEvent);
            }
            let sequence = event.sequence.ok_or(EventBatchError::MissingSequence)?;
            if sequence < 0 {
                return Err(EventBatchError::InvalidSequence);
            }
            if let Some(previous) = previous_sequence
                && sequence <= previous
            {
                return Err(EventBatchError::NonIncreasingSequence);
            }
            if let Some(cursor) = &event.cursor {
                let parsed = EventCursor::parse(cursor.as_str())
                    .map_err(|_| EventBatchError::InvalidCursor)?;
                if parsed.session_id() != &session_id {
                    return Err(EventBatchError::CursorSessionMismatch);
                }
                if parsed.sequence() != sequence {
                    return Err(EventBatchError::CursorSequenceMismatch);
                }
            } else {
                return Err(EventBatchError::MissingCursor);
            }
            previous_sequence = Some(sequence);
        }

        if let Some(cursor) = &next_cursor {
            let parsed =
                EventCursor::parse(cursor.as_str()).map_err(|_| EventBatchError::InvalidCursor)?;
            if parsed.session_id() != &session_id {
                return Err(EventBatchError::CursorSessionMismatch);
            }
            if let Some(last_sequence) = previous_sequence
                && parsed.sequence() < last_sequence
            {
                return Err(EventBatchError::CursorBeforeLastEvent);
            }
        } else if has_more {
            return Err(EventBatchError::MissingNextCursor);
        }

        Ok(Self {
            session_id,
            events,
            next_cursor,
            has_more,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventBatchError {
    MissingSessionId,
    SessionMismatch,
    TransientEvent,
    MissingSequence,
    InvalidSequence,
    NonIncreasingSequence,
    MissingCursor,
    InvalidCursor,
    CursorSessionMismatch,
    CursorSequenceMismatch,
    CursorBeforeLastEvent,
    MissingNextCursor,
}

impl fmt::Display for EventBatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::MissingSessionId => "event batch is missing a session id",
            Self::SessionMismatch => "event belongs to another session",
            Self::TransientEvent => "event batch contains a transient event",
            Self::MissingSequence => "durable event is missing a sequence",
            Self::InvalidSequence => "durable event has an invalid sequence",
            Self::NonIncreasingSequence => "event sequences are not strictly increasing",
            Self::MissingCursor => "durable event is missing a cursor",
            Self::InvalidCursor => "event cursor is invalid",
            Self::CursorSessionMismatch => "event cursor belongs to another session",
            Self::CursorSequenceMismatch => "event cursor does not match its sequence",
            Self::CursorBeforeLastEvent => "next cursor precedes the last event",
            Self::MissingNextCursor => "a paginated batch must include a next cursor",
        };
        f.write_str(message)
    }
}

impl std::error::Error for EventBatchError {}
