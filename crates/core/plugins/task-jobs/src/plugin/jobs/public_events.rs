//! `task.*` 事件的公开登记。
//!
//! 任务状态只存在于进程内的注册表，事件直接来自后台任务插件，不经过会话存储；
//! 信封外层的会话归属由契约的事件构造器填写，未绑定的会话在发布器被静默丢弃，
//! 不降级为全局事件。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};
use task_jobs_contracts::{TaskNotification, TaskProgress, TaskStarted};

/// 在插件激活时登记任务三事件；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    // 三条任务事件都按注册器形态登记：登记即声明发送范围（实例级），路由由信封
    // 外层的会话归属推导，载荷原样透传。对外的载荷裁剪（`_jobs_*` 路由、内部属性
    // 与终态事件的 started-only 属性）和 `parentSessionID` 注入全部在读侧的
    // conversions 表完成；父会话身份留在业务载荷，记录层不携带。
    let started = EventMapping::<TaskStarted>::envelope_typed(EventDelivery::Instance).into();
    let progress = EventMapping::<TaskProgress>::envelope_typed(EventDelivery::Instance).into();
    let notification =
        EventMapping::<TaskNotification>::envelope_typed(EventDelivery::Instance).into();
    vec![started, progress, notification]
}
