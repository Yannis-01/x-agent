//! goal 的目标更新事件：`session.goal.updated`。
//!
//! 业务接口在每次目标写入成功之后调用一个通知（[`crate::goal::service::GoalService::set_notifier`]）。本模块把通知
//! 接到 Cordis 的事件上：[`goal_update_notifier`] 返回通知闭包，它在给定的上下文上发布
//! `session.goal.updated`，内容是写入之后的完整目标；目标被清除时内容为空。
//!
//! 事件的载荷类型与事件名在 `goal-contracts` 里（[`SessionGoalUpdatedEvent`]）。宿主的事件转发表
//! 认识这个事件名，把它转给客户端；Runtime 不知道这个事件。
//!
//! 事件标识的写法与 Runtime 和会话控制器一致：`evt_<会话标识>_<序号>`，序号在插件代次内递增。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use context_management_contracts::SessionId;
use cordis_plugin_sdk::PluginRunContext;
use goal_contracts::{
    EventSessionGoalUpdated, EventSessionGoalUpdatedProperties, EventSessionGoalUpdatedType,
    SessionGoalUpdatedEvent,
};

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
    let sequence = Arc::new(AtomicU64::new(0));
    Arc::new(move |session, goal| {
        let event = EventSessionGoalUpdated {
            id: format!(
                "evt_{}_{}",
                session.as_str(),
                sequence.fetch_add(1, Ordering::Relaxed)
            ),
            field_type: EventSessionGoalUpdatedType::SessionGoalUpdated,
            properties: EventSessionGoalUpdatedProperties {
                session_id: session.to_string(),
                goal: goal.map(to_wire),
            },
        };
        let _ = emitter.emit::<SessionGoalUpdatedEvent>(event);
    })
}
