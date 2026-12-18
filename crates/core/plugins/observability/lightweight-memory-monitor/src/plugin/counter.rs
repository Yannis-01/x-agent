//! 活跃会话数：经 ITF-I01 的未结束操作清单统计未结束的会话操作。
//! 来源不可用或读取失败时为空；读取只查内存，不做 I/O。

use crate::collector::ActiveSessions;
use observability_service_contracts::{
    OperationKind, OperationQueryService, RecordedOperationState,
};
use std::{num::NonZeroUsize, sync::Arc};

/// 经未结束操作清单统计活跃会话数。
pub(crate) struct ActiveSessionCounter(Option<Arc<OperationQueryService>>);

impl ActiveSessionCounter {
    /// `query` 是激活时取得的未结束操作清单服务；没有它时活跃会话数缺席。
    pub(crate) fn new(query: Option<Arc<OperationQueryService>>) -> Self {
        Self(query)
    }
}

impl ActiveSessions for ActiveSessionCounter {
    fn count(&self) -> Option<u64> {
        let query = self.0.as_ref()?;
        let retained = query.health().ok()?.retained;
        if retained == 0 {
            return Some(0);
        }
        let limit = NonZeroUsize::new(retained)?;
        let page = query.recent(limit).ok()?;
        let sessions = page
            .operations
            .iter()
            .filter(|operation| {
                matches!(
                    operation.state,
                    RecordedOperationState::Active | RecordedOperationState::Finishing
                ) && is_session_operation(operation.start.kind)
            })
            .count();
        u64::try_from(sessions).ok()
    }
}

/// 判断一项操作是否为会话操作。
pub(crate) fn is_session_operation(kind: OperationKind) -> bool {
    match kind {
        // STUB(the session operation kind is not defined in Core yet; every current kind is a tool-runtime operation)
        OperationKind::ToolCall
        | OperationKind::ToolStage(_)
        | OperationKind::Registry(_)
        | OperationKind::Query(_)
        | OperationKind::Drain
        | OperationKind::Notification(_)
        | OperationKind::ResourceChange(_) => false,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/counter/tests.rs"]
mod tests;
