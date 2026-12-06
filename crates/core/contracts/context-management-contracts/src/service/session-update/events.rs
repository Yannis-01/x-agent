use crate::session::session_update::{SessionUpdateDecision, SessionUpdatePayload};
use cordis_rs::Event;

/// 会话更新前发布的 Cordis 事件，通过 `waterfall` 发布；订阅方的决策为 `Output`。
pub struct SessionUpdatePreEvent;

impl Event for SessionUpdatePreEvent {
    const NAME: &'static str = "session.update.pre";
    type Args = SessionUpdatePayload;
    type Output = SessionUpdateDecision;
}
