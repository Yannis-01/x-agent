//! session-meta-cwd 的 Cordis 事件声明。

use crate::session::session_meta_cwd::SessionCwdChangePayload;
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/session/cwd_change`，会话的当前工作目录切换完成后通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
///
/// 发布方只陈述"会话的工作目录已切换"这一事实，不针对任何消费方。需要响应的插件自行订阅，
/// 并发布各自领域的事件。
pub struct SessionCwdChangeEvent;

impl Event for SessionCwdChangeEvent {
    const NAME: &'static str = "session-management/session/cwd_change";
    type Args = EventEnvelope<SessionCwdChangePayload>;
    type Output = ();
}
