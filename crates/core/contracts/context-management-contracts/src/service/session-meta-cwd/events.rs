//! session-meta-cwd 的 Cordis 事件声明。

use crate::session::session_meta_cwd::SessionCwdChangePayload;
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/session/cwd_change`，会话的当前工作目录切换完成后通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
///
/// 发布方只陈述"会话的工作目录已切换"这一事实，不针对任何消费方。需要响应的插件自行订阅，
/// 并发布各自领域的事件；通过载荷的 [`CwdChangeKind`](crate::session::session_meta_cwd::CwdChangeKind)
/// 区分真实会话目录变化与 Worktree 的运行时目录变化。
pub struct SessionCwdChangeEvent;

impl Event for SessionCwdChangeEvent {
    const NAME: &'static str = "session-management/session/cwd_change";
    type Args = EventEnvelope<SessionCwdChangePayload>;
    type Output = ();
}

/// `session-management/session/cwd_change_sync`，工作目录切换完成后的同步刷新事件。
///
/// 发布方用 `parallel` 分发并等待所有订阅方完成，供需要在操作返回前落盘/刷新事实的业务方
/// 按需订阅；慢副作用（hooks、MCP 重连等）仍应订阅异步的 [`SessionCwdChangeEvent`]。订阅方
/// 失败只由发布方记日志，不影响目录切换结果。
pub struct SessionCwdChangeSyncEvent;

impl Event for SessionCwdChangeSyncEvent {
    const NAME: &'static str = "session-management/session/cwd_change_sync";
    type Args = EventEnvelope<SessionCwdChangePayload>;
    type Output = ();
}
