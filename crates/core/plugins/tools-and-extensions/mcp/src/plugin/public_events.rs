//! MCP 客户端发布的对外事件登记：问询的两个事件、工具列表变化的事件和配置变化的
//! 事件。
//!
//! 问询由本插件发起，事件直接来自 `ElicitationRegistry`，不经过会话存储；路由由
//! 信封外层推导（会话或工作区），载荷原样透传。工具列表的变化和配置的变化不属于
//! 任何会话，直接发给订阅了服务所在工作区的客户端。对外名与形状由读侧翻译表给出；
//! 配置变化的事件名和属性本身就是对外的形式，读取时不经过翻译。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};
use mcp_contracts::{
    ConfigChangedEvent, ElicitationCompletedEvent, ElicitationRequestedEvent, ToolsChangedEvent,
};

/// 在插件激活时登记 MCP 的四个对外事件；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<ElicitationRequestedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ElicitationCompletedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ToolsChangedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ConfigChangedEvent>::envelope_typed(EventDelivery::Instance).into(),
    ]
}
