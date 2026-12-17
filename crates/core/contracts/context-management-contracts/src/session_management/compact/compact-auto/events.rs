//! compact-auto 的事件契约。

use crate::session_management::compact::compact_auto::TokenWarningState;

/// `session-management/compact/token-warning-state-changed` 的业务属性，通过 `emit` 通知阈值告警更新；会话归属在外层。
#[derive(Clone)]
pub struct TokenWarningStateChangedArgs {
    pub state: TokenWarningState,
}

pub type OnTokenWarningStateChanged =
    fn(core_domain_events::EventEnvelope<TokenWarningStateChangedArgs>);
