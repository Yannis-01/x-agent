//! `session.goal.updated` 的注册器映射：登记即声明，信封原样交给发布口。
//!
//! 事件本身由 [`crate::goal::events`] 发射；本模块在插件激活时登记一条映射：这个事件发
//! SSE、实例级发送（按信封外层的会话路由）。映射不提供投影或路由闭包：路由由信封外层
//! 推导，载荷直通，对外形状由读侧的翻译表处理。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    EventDelivery, EventMapping, ErasedMapping, PublicEventMappingService,
};
use goal_contracts::SessionGoalUpdatedEvent;

/// 在插件激活时登记目标更新事件的公开映射；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<SessionGoalUpdatedEvent>::envelope_typed(EventDelivery::Instance).into(),
    ]
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
