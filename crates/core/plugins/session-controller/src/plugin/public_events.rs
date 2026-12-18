//! `session.status` 的公开事件登记。
//!
//! 会话状态是会话级事实，注册器形态只声明发送范围；路由由信封外层推导，
//! 只沿会话已有的 Scope 绑定发布，载荷原样透传。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};

use crate::SessionStatusEvent;

/// 在插件激活时登记状态事件的公开映射；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    vec![EventMapping::<SessionStatusEvent>::envelope_typed(EventDelivery::Instance).into()]
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
