//! `session` 插件生命周期事件的出口端口。
//!
//! 会话登记、状态恢复、关闭、删除以及消息的新增与移除抽象为 [`SessionEventSink`]，让实现只依赖一个窄接口：生产环境由
//! 插件适配层把事件转发到 Cordis 事件总线，测试以记录型假件替换。订阅方失败不得外溢到
//! 发布方，这条约束由实现方保证。
//!
//! 返回 [`BoxFuture`] 的方法要求实现方以 `parallel` 分发并等待全部订阅方执行完成，原因见各方法文档。

use context_management_contracts::session::session::{
    MessageCreatedPayload, SessionClosedPayload, SessionCreatedPayload, SessionDeletedPayload,
    SessionStateRestoredPayload,
};
use context_management_contracts::session::session_revert::events::MessageRemovedPayload;
use context_management_contracts::{BoxFuture, SessionId};

/// 接收 `session` 插件发布的生命周期事件。
pub trait SessionEventSink: Send + Sync {
    // 生命周期所有者先绑定公开事件的作用域，传代次以便失败回收时不误伤新会话。
    //
    // `disable_persistence` 是会话自身的持久化事实：不落盘的会话（静默 fork）只存在于进程内，
    // 它的事件不得进入公开事件日志。适配器据此声明绑定的可见性，业务侧不重复判断。
    fn bind_scope(
        &self,
        _session: &str,
        _workspace: &std::path::Path,
        _generation: u64,
        _disable_persistence: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    fn release_scope(&self, _session: &str, _generation: u64) {}
    /// 新会话登记完成后发布 `session-management/session/created`，并等待全部订阅方执行完成。
    ///
    /// 会话标识单独传递：通知事件以 `EventEnvelope` 包裹，业务属性里不再带 `session_id`。
    ///
    /// **仅新建**：恢复（open/resume）不发布本事件，恢复侧的订阅方由
    /// [`Self::state_restored`] 驱动；否则元数据初值 hook 会在每次恢复时重跑。
    ///
    /// fork 分叉出的会话在注册表里也是新会话，因此同样发布一次（顺序是 `state-restored` 之后）。
    ///
    /// 实现方以 `parallel` 分发并等待：订阅方在创建返回前跑 SessionStart hook、写会话消息
    /// （例如日期附件），不等待会让首轮"先读修订、再以该修订追加"与这些写入并发抢修订。
    /// 订阅方失败只记 warn，不外溢到创建结果。
    fn created<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionCreatedPayload,
    ) -> BoxFuture<'a, ()>;
    /// 转录恢复后发布 `session-management/session/state-restored`，并等待全部订阅方执行完成。
    ///
    /// 与 [`Self::created`] 同理：订阅方在恢复返回前重放状态、跑 SessionStart hook（`resume`），
    /// 实现方以 `parallel` 分发并等待；订阅方失败只记 warn，不外溢到恢复结果。
    fn state_restored<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionStateRestoredPayload,
    ) -> BoxFuture<'a, ()>;
    /// 会话完成 dispose 后发布 `session-management/session/next/closed`。
    fn closed(&self, session_id: &SessionId, payload: SessionClosedPayload);
    /// 一条消息追加成功并进入视图后发布 `session-management/message/created`。
    ///
    /// 只由追加发布：插入、替换写入的消息不算新追加的消息。
    fn message_created(&self, session_id: &SessionId, payload: MessageCreatedPayload);
    /// 一条消息被删除或回退移除后发布 `session-management/message/removed`；每条被移除的消息各发布一次。
    fn message_removed(&self, session_id: &SessionId, payload: MessageRemovedPayload);
    /// 会话删除完成（元数据与转录都已移除）后发布 `session-management/session/next/deleted`。
    ///
    /// 通知型事件，没有决策可返回：实现方以 `parallel` 分发并等待全部订阅方执行完成，
    /// 订阅方失败只记 warn，不外溢到删除结果。
    fn deleted<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionDeletedPayload,
    ) -> BoxFuture<'a, ()>;
}
