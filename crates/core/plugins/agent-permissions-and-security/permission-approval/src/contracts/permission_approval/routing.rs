//! 审批请求对外归属的会话口径。
//!
//! 列表出参、按会话过滤和通知事件必须对同一个请求给出同一个会话，客户端才能把
//! `permission.asked` 事件和 `permission.list` 的条目对应起来。口径只有一条规则：
//! 调用方随请求带来代理身份时取身份里的主会话，否则保持请求的原始会话。审批模块不判断
//! 请求来自主代理还是子代理，只读取这份已经冻结的事实。

use super::model::AskRequestView;

/// 请求对外归属的会话：子代理发起的按身份里的主会话，其余保持原会话。
/// 没有原始会话的请求没有对外接收者，返回 `None`。
pub(crate) fn routing_session(view: &AskRequestView) -> Option<&str> {
    let origin = view.scope.session.as_deref()?;
    Some(
        view.identity
            .as_ref()
            .map(|identity| identity.main_session_id.as_str())
            .unwrap_or(origin),
    )
}
