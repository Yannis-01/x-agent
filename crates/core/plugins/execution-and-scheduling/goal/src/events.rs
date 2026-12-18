//! goal 的目标更新事件：`session.goal.updated`。
//!
//! 业务接口在每次目标写入成功之后调用一个通知（[`crate::goal::service::GoalService::set_notifier`]）。本模块把通知
//! 接到 Cordis 的事件上：[`goal_update_notifier`] 返回通知闭包，它在给定的上下文上发布
//! `session.goal.updated`，内容是写入之后的完整目标；目标被清除时内容为空。
//!
//! 事件的载荷类型与事件名在 `goal-contracts` 里（[`SessionGoalUpdatedEvent`]）。宿主的事件转发表
//! 认识这个事件名，把它转给客户端；Runtime 不知道这个事件。
//!
//! # 统一信封
//!
//! 进程内事件用统一信封（`goal_contracts::EventEnvelope`）发布：业务数据（写入之后的完整目标）
//! 在 `properties` 里，外层由 [`SessionGoalUpdatedEvent::envelope`] 组装——可见性固定为对外、
//! 来源是发布插件、会话路由由外层 `session_id` 携带。编号与时间在发布时生成（见
//! [`crate::goal::event_envelope`]）：编号是按时间有序的 36 位 UUID 串（UUIDv7 布局），
//! 时间是 RFC 3339 的 UTC 毫秒。公开投影据此按会话路由，不再从载荷取会话。

use std::sync::Arc;

use context_management_contracts::SessionId;
use cordis_plugin_sdk::PluginRunContext;
use goal_contracts::{EventSessionGoalUpdatedProperties, SessionGoalUpdatedEvent};

use crate::goal::event_envelope::{now_event_id, now_rfc3339};
use crate::goal::state::Goal;
use crate::goal::wire::to_wire;

/// 构造目标更新事件的通知，把它交给 [`crate::goal::service::GoalService::set_notifier`]。
///
/// `context` 是发布事件的上下文，通常是插件代次的运行上下文。
///
/// 发布失败时忽略，做法与会话控制器的 `session.status` 相同：目标已经写入成功，事件只是让
/// 客户端少刷新一次，不能反过来影响已经成功的写入。
pub fn goal_update_notifier(
    context: &PluginRunContext,
) -> Arc<dyn Fn(&SessionId, Option<&Goal>) + Send + Sync> {
    let emitter = context.clone();
    Arc::new(move |session, goal| {
        let event = SessionGoalUpdatedEvent::envelope(
            now_event_id(),
            now_rfc3339(),
            session.as_str(),
            EventSessionGoalUpdatedProperties {
                session_id: session.to_string(),
                goal: goal.map(to_wire),
            },
        );
        let _ = emitter.emit::<SessionGoalUpdatedEvent>(event);
    })
}
