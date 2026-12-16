use crate::session_management::compact::compact_auto::TokenWarningStateChangedArgs;
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/compact/token-warning-state-changed`，阈值告警状态更新时通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
pub struct TokenWarningStateChangedEvent;

impl Event for TokenWarningStateChangedEvent {
    const NAME: &'static str = "session-management/compact/token-warning-state-changed";
    type Args = EventEnvelope<TokenWarningStateChangedArgs>;
    type Output = ();
}
