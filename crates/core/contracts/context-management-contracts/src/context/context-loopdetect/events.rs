//! context-loopdetect 的领域事件。

use crate::context::context_loopdetect::LoopDetectedSignal;
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/loop/detected`，检测命中后由本插件发布；业务属性放在 `EventEnvelope` 里，会话归属在外层。
///
/// 载荷包含会话、级别、重试次数、复读对象摘要与命中计数。宿主把本事件投影成公开 SSE；
/// 本插件不直接写 SSE 通道。
pub struct LoopDetectedEvent;

impl Event for LoopDetectedEvent {
    const NAME: &'static str = "session-management/loop/detected";
    type Args = EventEnvelope<LoopDetectedSignal>;
    type Output = ();
}
