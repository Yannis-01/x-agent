//! session-meta 的事件端口：把内部 hook 与对外通知映射为可替换的异步回调。
//!
//! 生产适配器（Cordis）把这些方法映射到 `session.meta.change.pre` waterfall、
//! `session.meta.change.post`、`session.meta.create`、`session.meta.resume` 四个内部 hook，
//! 以及唯一的对外公共事件 `session.updated`；测试可注入记录型实现。
//!
//! 内部 hook 不作为公共事件协议：`create` / `change.pre` / `change.post` / `resume` 只供
//! 领域插件协作，客户端可见的变更通知只有 [`MetaEventPort::updated`]。

use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::session::session_meta::{
    MetaChangeDecision, MetaChangePayload, MetaCreateDecision, MetaCreatePayload,
    MetaResumePayload, SessionMetaUpdatedPayload,
};

/// 元数据变更与生命周期事件的出口。
pub trait MetaEventPort: Send + Sync {
    /// 变更前（内部 hook）：订阅方可放行、改写值或拦截。
    fn change_pre<'a>(&'a self, payload: MetaChangePayload) -> BoxFuture<'a, MetaChangeDecision>;

    /// 变更生效后（内部 hook）：通知订阅方落盘后的最终值。
    fn change_post<'a>(&'a self, payload: MetaChangePayload) -> BoxFuture<'a, ()>;

    /// 会话创建后（内部 hook）：业务领域插件在订阅方内写入初值。
    fn create<'a>(&'a self, payload: MetaCreatePayload) -> BoxFuture<'a, MetaCreateDecision>;

    /// 恢复回填结束（内部 hook）：报告生效与失效的键。
    fn resume<'a>(&'a self, payload: MetaResumePayload) -> BoxFuture<'a, ()>;

    /// 对外公共通知：`session.updated`，每次耐久提交后只发布一次。
    fn updated<'a>(&'a self, payload: SessionMetaUpdatedPayload) -> BoxFuture<'a, ()>;
}
