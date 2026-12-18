//! session-worktree 的 Cordis 事件声明。

use crate::session::session_worktree::{SessionWorktreeEnterPayload, SessionWorktreeExitPayload};
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/session/worktree_enter`，会话进入或恢复激活隔离 Worktree 后通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
///
/// 发布方只陈述"会话已进入隔离 Worktree"这一事实，不针对任何消费方；需要区分普通 `cd` 与隔离
/// Worktree 上下文的插件可自行订阅本事件。
pub struct SessionWorktreeEnterEvent;

impl Event for SessionWorktreeEnterEvent {
    const NAME: &'static str = "session-management/session/worktree_enter";
    type Args = EventEnvelope<SessionWorktreeEnterPayload>;
    type Output = ();
}

/// `session-management/session/worktree_exit`，会话退出隔离 Worktree 并切回原工作目录后通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
///
/// 发布方只陈述"会话已退出隔离 Worktree"这一事实，不针对任何消费方；需要清理 Worktree 相关提示或
/// 状态的插件可自行订阅本事件。
pub struct SessionWorktreeExitEvent;

impl Event for SessionWorktreeExitEvent {
    const NAME: &'static str = "session-management/session/worktree_exit";
    type Args = EventEnvelope<SessionWorktreeExitPayload>;
    type Output = ();
}
