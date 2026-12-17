//! session-meta 的事件端口：把内部 hook 与对外通知映射为可替换的异步回调。
//!
//! 生产适配器（Cordis）把这些方法映射到 `session-management/pre/session-meta-change` waterfall、
//! `session-management/post/session-meta-change`、`session-management/session-meta/create`、
//! `session-management/session-meta/resume` 四个内部 hook，以及唯一的对外公共事件
//! `session-management/session/updated`；测试可注入记录型实现。
//!
//! 内部 hook 不作为公共事件协议：`create` / `change.pre` / `change.post` / `resume` 只供
//! 领域插件协作，客户端可见的变更通知只有 [`MetaEventPort::updated`]。
//!
//! 通知事件以 `EventEnvelope` 包裹，业务属性不带 `session_id`，会话标识作为独立参数传递；
//! waterfall 的 `change_pre` 不使用外层，载荷仍带 `session_id`。

use context_management_contracts::session::session_meta::{
    MetaChangeDecision, MetaChangePayload, MetaCreatePayload, MetaResumePayload,
    SessionMetaUpdatedPayload,
};
use context_management_contracts::{BoxFuture, SessionId};

/// 元数据变更与生命周期事件的出口。
pub trait MetaEventPort: Send + Sync {
    /// 变更前（内部 hook）：订阅方可放行、改写值或拦截。
    fn change_pre<'a>(&'a self, payload: MetaChangePayload) -> BoxFuture<'a, MetaChangeDecision>;

    /// 变更生效后（内部 hook）：通知订阅方落盘后的最终值。
    fn change_post<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: MetaChangePayload,
    ) -> BoxFuture<'a, ()>;

    /// 会话创建后（内部 hook）：把创建会话的请求参数转交给订阅方，由它们写入初值。
    fn create<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: MetaCreatePayload,
    ) -> BoxFuture<'a, ()>;

    /// 恢复回填结束（内部 hook）：报告生效与失效的键。
    fn resume<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: MetaResumePayload,
    ) -> BoxFuture<'a, ()>;

    /// 对外公共通知：`session-management/session/updated`，每次耐久提交后只发布一次。
    fn updated<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionMetaUpdatedPayload,
    ) -> BoxFuture<'a, ()>;
}
