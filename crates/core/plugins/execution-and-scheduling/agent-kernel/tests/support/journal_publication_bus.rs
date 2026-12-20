//! 内核测试的发布接缝：以独立 EventJournal 实现去重与回执。
//!
//! 生产路径不再有 journal 直写口（宿主接缝走作用域绑定的 cordis 事件路径）；
/// 这份实现只服务内核单测，通过 `tests/support` 挂入，不进入生产面。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use agent_event_journal::{EventJournal, JournalError};
use core_contracts::sse_event::{EventAppendInput, EventAppendReceipt};

use codeagent_plugin_agent_kernel::{PublicationBus, PublicationFailure};

/// 直接持有 journal 的发布接缝实现（内核测试用）。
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

    fn publish<'a>(
        &'a self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Pin<Box<dyn Future<Output = Result<EventAppendReceipt, PublicationFailure>> + Send + 'a>>
    {
        let result = self
            .journal
            .append(workspace, key, issued_at, input)
            .map_err(|error| match error {
                JournalError::PublicationConflict => PublicationFailure::Conflict,
                JournalError::PublicationExpired => PublicationFailure::WindowExpired,
                JournalError::InvalidPublication => PublicationFailure::Invalid,
                _ => PublicationFailure::Unavailable,
            });
        Box::pin(std::future::ready(result))
    }
}
