//! compact-auto 的事件契约。

use crate::SessionId;
use crate::session_management::compact::compact_auto::TokenWarningState;

/// `compact.token_warning_state_changed` 的载荷，通过 `emit` 通知阈值告警更新。
#[derive(Clone)]
pub struct TokenWarningStateChangedArgs {
    pub session_id: SessionId,
    pub state: TokenWarningState,
}

pub type OnTokenWarningStateChanged = fn(TokenWarningStateChangedArgs);
