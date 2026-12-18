//! 进程内当前活跃会话的契约。

use cordis_rs::{Event, Service};
use core_contracts::SessionId;
use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
};

/// 内核当前活跃会话及其工作目录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveSession {
    pub session_id: SessionId,
    pub cwd: PathBuf,
}

/// 活跃会话变化通知；`None` 表示当前没有属于本进程的活跃会话。
#[derive(Clone, Debug)]
pub struct ActiveSessionChanged {
    pub active: Option<ActiveSession>,
}

pub struct ActiveSessionChangedEvent;

/// `session-management/session/active-changed`：TUI 调用 `session.setActive` 后发布。
impl Event for ActiveSessionChangedEvent {
    const NAME: &'static str = "session-management/session/active-changed";
    type Args = ActiveSessionChanged;
    type Output = ();
}

/// 进程级当前活跃会话服务。
pub struct ActiveSessionService {
    active: Arc<RwLock<Option<ActiveSession>>>,
}

impl Service for ActiveSessionService {
    const NAME: &'static str = "session-active";
}

impl Default for ActiveSessionService {
    fn default() -> Self {
        Self {
            active: Arc::new(RwLock::new(None)),
        }
    }
}

impl ActiveSessionService {
    pub fn current(&self) -> Option<ActiveSession> {
        self.active.read().ok().and_then(|active| active.clone())
    }

    pub fn set(&self, active: Option<ActiveSession>) {
        if let Ok(mut current) = self.active.write() {
            *current = active;
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/context_management/session_active/tests.rs"]
mod tests;
