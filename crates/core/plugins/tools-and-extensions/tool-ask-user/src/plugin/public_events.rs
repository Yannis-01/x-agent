//! 向用户提问这一组事件的公开登记。
//!
//! 问答状态是会话级事实，注册器形态只声明发送范围；路由由信封外层推导，
//! 只沿会话已有的 Scope 绑定发布，载荷原样透传。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};

use crate::question::{QuestionAsked, QuestionRejected, QuestionReplied};

/// 在插件激活时登记问答三事件；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<QuestionAsked>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<QuestionReplied>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<QuestionRejected>::envelope_typed(EventDelivery::Instance).into(),
    ]
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
