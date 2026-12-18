//! `session.hook_*` 两条通知事件的公开登记。
//!
//! 登记即声明：发送范围是实例级（路由由信封外层的会话归属推导），载荷原样透传，
//! 账本记录的事件名就是对外事件名（wire 名 = 账本名）；wire 载荷形状（camelCase、
//! 空值省略、`exitCode` 浮点）由 sdk-integration 的读侧翻译条目生成。旧行为里的
//! 会话绑定解析与载荷整形不在插件内复现。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};
use hook_management_contracts::services::{HookExecutionEvent, HookOutputEvent};

/// 在插件激活时登记 hook 两条通知事件；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    let execution =
        EventMapping::<HookExecutionEvent>::envelope_typed(EventDelivery::Instance).into();
    let output = EventMapping::<HookOutputEvent>::envelope_typed(EventDelivery::Instance).into();
    vec![execution, output]
}
