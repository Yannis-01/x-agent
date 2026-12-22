//! 压缩提交后的对外通知：`session-management/compact/boundary` 与
//! `session-management/session/compacted`。

use crate::codeagent::event_envelope::{envelope_for, public_envelope_for};
use context_management_contracts::session_management::compact::{
    CompactBoundary, CompactionCommitted, SessionCompacted,
};
use context_management_contracts::session_management::service::compact::{
    CompactBoundaryEvent, SessionCompactedEvent,
};
use core_contracts::SessionId;

use super::{Compact, LOG_TARGET};

impl Compact {
    /// 提交后发布 `session-management/compact/boundary` 与
    /// `session-management/session/compacted`；会话标识由外层携带。
    ///
    /// `session-management/compact/boundary` 仍是 `emit`：它只是提交事实的通知，订阅方按原语义分离执行。
    /// `session-management/session/compacted` 改为 `parallel` 并等待全部订阅方完成：订阅方在压缩收尾里重放 SessionStart
    /// hook（`compact`）并重新注入上下文，不等待会让压缩后的首次"读修订再追加"与这些写入并发抢
    /// 修订。订阅方失败只记 warn，不影响已经提交的压缩结果。
    pub(super) async fn publish_committed(
        &self,
        session_id: &SessionId,
        operation_id: &str,
        committed: &CompactionCommitted,
    ) {
        let context = self.run.context();
        if let Err(_publish) =
            context.emit::<CompactBoundaryEvent>(public_envelope_for::<CompactBoundaryEvent, _>(
                session_id,
                CompactBoundary {
                    operation_id: operation_id.to_owned(),
                    trigger: committed.trigger,
                    pre_tokens: committed.pre_tokens,
                    messages_summarized: committed.messages_summarized,
                    preserved_segment: committed.preserved_segment,
                },
            ))
        {
            agent_telemetry::event!(Warn, "compact_boundary_publish_failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = "publish" }, "compact_boundary_publish_failed");
        }
        if let Err(_publish) = context
            .parallel::<SessionCompactedEvent>(public_envelope_for::<SessionCompactedEvent, _>(
                session_id,
                SessionCompacted {
                    operation_id: operation_id.to_owned(),
                    revision: committed.revision.clone(),
                    trigger: committed.trigger,
                },
            ))
            .await
        {
            agent_telemetry::event!(Warn, "session_compacted_publish_failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = "publish" }, "session_compacted_publish_failed");
        }
    }
}
