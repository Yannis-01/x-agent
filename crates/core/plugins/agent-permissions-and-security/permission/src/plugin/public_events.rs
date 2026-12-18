//! 权限插件发出的会话权限模式、规则和额外工作目录通知的公开投影。
//!
//! 三条事件都用注册器形态登记：登记即声明发送范围，路由由信封外层推导，载荷原样透传。
//! 模式切换与规则变更的账本记录按进程事件名（领域名）落账，SSE 发送前在读侧翻译表里
//! 换成对外事件名与 SDK 载荷；额外工作目录的事件名本身就是对外事件名，读侧直通注入
//! 会话标识。没有会话的规则变更不发信封：工作区级事实落一条工作区记录，进程级事实
//! 在派发点保持静默。

use crate::contracts::services::permission::events::{
    PermissionRulesUpdated, PermissionSessionModeChanged, WorkingDirectoriesUpdated,
};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};

/// 在插件激活时登记权限事实的公开映射；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    // 会话权限模式切换。
    let mode_changed =
        EventMapping::<PermissionSessionModeChanged>::envelope_typed(EventDelivery::Instance)
            .into();
    // 规则变更：会话级信封按会话路由；工作区级信封落一条工作区记录，由读侧决定输出。
    let rules_updated =
        EventMapping::<PermissionRulesUpdated>::envelope_typed(EventDelivery::Instance).into();
    // 额外工作目录变化：事件名即对外事件名，会话归属由信封外层携带。
    let directories_updated =
        EventMapping::<WorkingDirectoriesUpdated>::envelope_typed(EventDelivery::Instance).into();
    vec![mode_changed, rules_updated, directories_updated]
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
