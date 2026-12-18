//! `todo.updated` 的公开事件登记。
//!
//! 待办与任务列表只存在于工具插件的内存与任务目录，变更由工具插件直接发出，
//! 不经过会话存储。注册器形态只声明发送范围；路由由信封外层推导，只沿会话
//! 已有的 Scope 绑定发布，载荷原样透传。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};

use crate::TodoUpdated;

/// 在插件激活时登记待办事件；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    vec![EventMapping::<TodoUpdated>::envelope_typed(EventDelivery::Instance).into()]
}
