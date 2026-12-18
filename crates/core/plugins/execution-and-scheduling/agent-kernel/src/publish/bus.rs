//! 以独立 EventJournal 实现发布接缝：与 SseEventBusService 共用同一 journal 类型
//! 与发布键去重（agent_event_journal::EventJournal::append）。

use std::sync::Arc;

use agent_event_journal::{EventJournal, JournalError};
use core_contracts::sse_event::{EventAppendInput, EventAppendReceipt};

use super::{PublicationBus, PublicationFailure};

/// 直接持有 journal 的发布接缝实现（内核测试与独立装配用）。
pub struct JournalPublicationBus {
    journal: Arc<EventJournal>,
}

impl JournalPublicationBus {
    /// 以给定 journal 构造发布接缝。
    pub fn new(journal: Arc<EventJournal>) -> Self {
        Self { journal }
    }
}

impl PublicationBus for JournalPublicationBus {
    fn journal(&self) -> Arc<EventJournal> {
        Arc::clone(&self.journal)
    }

    fn publish(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, PublicationFailure> {
        self.journal
            .append(workspace, key, issued_at, input)
            .map_err(|error| match error {
                JournalError::PublicationConflict => PublicationFailure::Conflict,
                JournalError::PublicationExpired => PublicationFailure::WindowExpired,
                JournalError::InvalidPublication => PublicationFailure::Invalid,
                _ => PublicationFailure::Unavailable,
            })
    }
}
