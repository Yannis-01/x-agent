//! 工具执行阶段跟踪：由 `agent-runtime/loop-stage` 的 `Before/After(ToolExecution)` 维护
//! 当前正在执行的工具调用标识。上下文组装据此把在途调用从请求里移除，避免把仍在执行的
//! 工具误标成“结果丢失”。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use core_contracts::SessionId;

/// 按会话登记正在执行的工具调用标识。
#[derive(Clone, Default)]
pub(crate) struct ToolPhaseTracker {
    active: Arc<Mutex<HashMap<SessionId, HashSet<String>>>>,
}

impl ToolPhaseTracker {
    /// 登记一次工具执行；同一会话重复进入时以新批次为准。
    pub(crate) fn begin(&self, session_id: &SessionId, ids: HashSet<String>) {
        self.entries().insert(session_id.clone(), ids);
    }

    /// 工具执行结束或运行收尾：移除该会话的登记。
    pub(crate) fn end(&self, session_id: &SessionId) {
        self.entries().remove(session_id);
    }

    /// 所有会话当前在途的调用标识。
    ///
    /// 子代理会话 fork 自父会话时，父会话正在执行的工具调用会随消息进入子会话；
    /// 用全局集合可以让子会话也把这些调用从请求里移除。
    pub(crate) fn inflight(&self) -> HashSet<String> {
        self.entries().values().flatten().cloned().collect()
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<SessionId, HashSet<String>>> {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context/tool_phase.rs"]
mod tests;
