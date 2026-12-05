use crate::session_management::compact::compact_auto::TokenWarningStateChangedArgs;
use cordis_rs::Event;

/// 阈值告警状态更新时发布的 Cordis 事件 `compact/token-warning-state-changed`，通过 `emit` 分发。
pub struct TokenWarningStateChangedEvent;

impl Event for TokenWarningStateChangedEvent {
    const NAME: &'static str = "compact/token-warning-state-changed";
    type Args = TokenWarningStateChangedArgs;
    type Output = ();
}
