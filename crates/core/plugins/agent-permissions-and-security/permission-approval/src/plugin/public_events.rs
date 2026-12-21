//! 审批插件公开事件的注册器登记。
//!
//! 四条事件都按注册器形态登记：登记即声明发送范围（实例级），路由由信封外层推导，
//! 载荷原样透传。对外的字段整形与事件名翻译全部在读侧的 conversions 表完成；子代理
//! 询问的路由目标由发布方在信封外层填写（见 `permission_approval::publish_permission_events`）。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};
use permission_contracts::events::{
    PermissionRequestAsked, PermissionRequestEffectResolved, PermissionRequestResolved,
    PermissionRequestTimedOut,
};

/// 在插件激活时登记审批事件的公开映射；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    // 审批请求提出：补全消息归属并按身份里的主会话路由后，信封原样发布。
    let asked =
        EventMapping::<PermissionRequestAsked>::envelope_typed(EventDelivery::Instance).into();
    // 审批请求到期。
    let timeout =
        EventMapping::<PermissionRequestTimedOut>::envelope_typed(EventDelivery::Instance).into();
    // 审批请求终态：用户回复、拒绝、到期或取消。
    let resolved =
        EventMapping::<PermissionRequestResolved>::envelope_typed(EventDelivery::Instance).into();
    // 长期授权结果：用户选择“始终允许”后的实际生效情况。
    let effect_resolved = EventMapping::<PermissionRequestEffectResolved>::envelope_typed(
        EventDelivery::Instance,
    )
    .into();
    vec![asked, timeout, resolved, effect_resolved]
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
