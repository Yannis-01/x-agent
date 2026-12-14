//! 会话级检测状态：按 `session_id` 隔离的检测器集合。
//!
//! 每个会话持有两份**互不共用状态**的检测器（内容复读、工具复读），由 [`SessionStore`] 的
//! `Mutex` 保护。条目在该会话首次被检测或被接口触及时创建，在会话关闭事件里释放，
//! 数量只随活跃会话增长，不随轮次增长。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use context_management_contracts::SessionId;
use context_management_contracts::context::context_loopdetect::{
    LoopDetectorConfig, LoopType, SessionLoopState, ToolCallLoopConfig,
};

use super::content::ContentDetector;
use super::tool_call::ToolCallDetector;

/// 单会话的检测器组。
pub(super) struct SessionEntry {
    /// 内容复读检测器。
    pub content: ContentDetector,
    /// 工具复读检测器。
    pub tool: ToolCallDetector,
    /// 本轮已中止、等待轮次结束消费的复读类型。
    pub pending: Option<LoopType>,
    /// 待注入的纠偏反馈文本：中止时暂存，下一次轮次开始时写入会话。
    pub feedback: Option<String>,
    /// 是否允许宿主重试本轮：中止时置位，下一轮开始或终止恢复时清除。
    pub retry_pending: bool,
}

impl SessionEntry {
    /// 新建会话状态；`now_ms` 作为内容检测器的定时器起点。
    pub(super) fn new(
        config: &LoopDetectorConfig,
        tool_config: &ToolCallLoopConfig,
        now_ms: u64,
    ) -> Self {
        Self {
            content: ContentDetector::new(config, now_ms),
            tool: ToolCallDetector::new(tool_config),
            pending: None,
            feedback: None,
            retry_pending: false,
        }
    }

    /// 只读状态快照。
    pub(super) fn snapshot(&self) -> SessionLoopState {
        SessionLoopState {
            content_detected: self.content.loop_detected(),
            tool_detected: self.tool.loop_detected(),
            content_retry_count: self.content.retry_count(),
            tool_retry_count: self.tool.retry_count(),
            skip_detection: self.content.skip_detection() || self.tool.skip_detection(),
            non_tool_loop_turns: self.tool.non_tool_loop_turns(),
        }
    }

    /// 登记本轮因复读中止，等待轮次结束消费。
    pub(super) fn note_pending(&mut self, loop_type: LoopType) {
        self.pending = Some(loop_type);
    }

    /// 取走本轮中止登记；没有登记说明本轮不是由本插件中止的。
    pub(super) fn take_pending(&mut self) -> Option<LoopType> {
        self.pending.take()
    }

    /// 某类复读的当前重试次数。
    pub(super) fn retry_count(&self, loop_type: LoopType) -> u32 {
        match loop_type {
            LoopType::ChantingIdenticalSentences => self.content.retry_count(),
            LoopType::ConsecutiveIdenticalToolCalls => self.tool.retry_count(),
        }
    }

    /// 暂存待注入的纠偏反馈；同一轮已有暂存时保留最新一份。
    pub(super) fn stash_feedback(&mut self, text: String) {
        self.feedback = Some(text);
    }

    /// 取走待注入的纠偏反馈。
    pub(super) fn take_feedback(&mut self) -> Option<String> {
        self.feedback.take()
    }

    /// 允许宿主重试本轮。
    pub(super) fn request_retry(&mut self) {
        self.retry_pending = true;
    }

    /// 清除重试许可。
    pub(super) fn clear_retry(&mut self) {
        self.retry_pending = false;
    }
}

/// 会话状态的字典。
pub(super) struct SessionStore {
    sessions: Mutex<HashMap<SessionId, SessionEntry>>,
}

impl SessionStore {
    /// 空字典。
    pub(super) fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// 加锁；锁中毒时沿用内部数据（检测状态是纯内存缓存，沿用比 panic 更安全）。
    fn locked(&self) -> MutexGuard<'_, HashMap<SessionId, SessionEntry>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 取出（必要时创建）会话状态并执行 `action`。
    pub(super) fn with_entry<T>(
        &self,
        session_id: &SessionId,
        config: &LoopDetectorConfig,
        tool_config: &ToolCallLoopConfig,
        now_ms: u64,
        action: impl FnOnce(&mut SessionEntry) -> T,
    ) -> T {
        let mut sessions = self.locked();
        let entry = sessions
            .entry(session_id.clone())
            .or_insert_with(|| SessionEntry::new(config, tool_config, now_ms));
        action(entry)
    }

    /// 读快照；未知会话返回默认真值，不创建条目。
    pub(super) fn snapshot(&self, session_id: &SessionId) -> SessionLoopState {
        self.locked()
            .get(session_id)
            .map(SessionEntry::snapshot)
            .unwrap_or_default()
    }

    /// 会话关闭时释放状态。
    pub(super) fn remove(&self, session_id: &SessionId) {
        self.locked().remove(session_id);
    }
}

impl Default for SessionStore {
    fn default() -> Self {
        Self::new()
    }
}
