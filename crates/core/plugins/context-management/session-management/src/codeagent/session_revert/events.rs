//! session-revert 的事件出口：把回退结果映射为可替换的事件发布口。
//!
//! 生产适配器（Cordis）把两个方法分别映射到 `session-management/message/removed` 与
//! `session-management/session/reverted` 公共事件；
//! 测试可注入记录型实现，不依赖 Cordis 运行时。
//! 通知事件以 `EventEnvelope` 包裹，业务属性不带 `session_id`，会话标识作为独立参数传递。
//!
//! 事件发布失败只记 warn：回退已完成，通知失败不应把成功回退改判为失败。

use context_management_contracts::session::session_revert::{
    MessageRemovedPayload, SessionRevertedPayload,
};
use context_management_contracts::{BoxFuture, SessionId};

/// 回退相关事件的出口。
pub trait RevertEventPort: Send + Sync {
    /// 逐条发布 `session-management/message/removed`：一条消息离开会话视图后调用一次。
    fn message_removed<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: MessageRemovedPayload,
    ) -> BoxFuture<'a, ()>;

    /// 发布 `session-management/session/reverted`：整次回退完成后调用一次。
    fn session_reverted<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionRevertedPayload,
    ) -> BoxFuture<'a, ()>;
}
