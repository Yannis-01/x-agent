//! 组件测试使用的内存回放窗口；只确认 LiveOnly。
//!
//! SQLite 短期回放窗口经 `codeagent-plugin-session-management` 的存储领域方法
//! 装配（表与序号空间与 Core `events` 完全隔离）；本模块只提供内存降级
//! 实现。EventBus 只依赖 `core_contracts::EventService` 端口。

use core_contracts::sse_event::{EventService, NO_SESSION_BUCKET, ReplayOutcome, ServerEvent};
use std::{
    collections::VecDeque,
    sync::{RwLock, RwLockReadGuard},
};

/// 内存事件服务：有界 `VecDeque`，仅供显式测试装配，生产必须使用持久后端。
pub struct InMemoryEventService {
    events: RwLock<VecDeque<ServerEvent>>,
    max_entries: usize,
}

impl InMemoryEventService {
    /// 创建内存事件服务；`max_entries` 为窗口条数上限。
    pub fn new(max_entries: usize) -> Self {
        Self {
            events: RwLock::new(VecDeque::new()),
            max_entries: max_entries.max(1),
        }
    }

    fn events(&self) -> RwLockReadGuard<'_, VecDeque<ServerEvent>> {
        self.events
            .read()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn replay(&self, filter_session: Option<&str>, after: Option<u64>) -> ReplayOutcome {
        let events = self.events();
        let mut rows: Vec<ServerEvent> = Vec::new();
        let mut has_cursor = false;
        for event in events.iter() {
            if let Some(session) = filter_session {
                let bucket = event.session_id.as_deref().unwrap_or(NO_SESSION_BUCKET);
                if bucket != session {
                    continue;
                }
            }
            if let Some(cursor) = after {
                if event.sequence == cursor {
                    has_cursor = true;
                }
                if event.sequence <= cursor {
                    continue;
                }
            }
            rows.push(event.clone());
        }
        // 游标事件不在窗口内即视为不可确认（窗口被淘汰或指向旧实例），由上层决定截断通知。
        let truncated = after.is_some() && !has_cursor;
        ReplayOutcome {
            events: rows,
            truncated,
        }
    }
}

impl EventService for InMemoryEventService {
    fn persistent(&self) -> bool {
        false
    }
    fn append(&self, event: &ServerEvent) {
        let mut events = self
            .events
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if events.len() >= self.max_entries {
            events.pop_front();
        }
        events.push_back(event.clone());
    }

    fn replay_all(&self, after: Option<u64>) -> ReplayOutcome {
        self.replay(None, after)
    }

    fn replay_session(&self, session_id: &str, after: Option<u64>) -> ReplayOutcome {
        self.replay(Some(session_id), after)
    }

    fn ensure_ready(&self) {}

    fn max_sequence(&self) -> u64 {
        self.events()
            .back()
            .map(|event| event.sequence)
            .unwrap_or(0)
    }
}
