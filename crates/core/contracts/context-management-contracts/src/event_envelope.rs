//! 统一事件外层上与会话归属相关的读取辅助。
//!
//! `session-management` 组件发布的通知事件 `Args` 都是 [`EventEnvelope<P>`]：会话归属写在外层
//! `session_id`，业务属性 `P` 不再重复会话标识。订阅方通过 [`SessionEventEnvelope::session_id`]
//! 取回类型化会话，不必各自把外层字符串转成 `SessionId`。

use core_contracts::SessionId;
use core_domain_events::EventEnvelope;

/// 从带统一外层的事件读取类型化会话标识。
pub trait SessionEventEnvelope {
    /// 外层填写的会话标识；发布方没有填写时为空标识。
    fn session_id(&self) -> SessionId;
}

impl<P> SessionEventEnvelope for EventEnvelope<P> {
    fn session_id(&self) -> SessionId {
        self.session_id
            .as_deref()
            .map_or_else(SessionId::default, SessionId::new)
    }
}
