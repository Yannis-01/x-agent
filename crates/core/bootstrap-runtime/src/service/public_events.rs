//! 公开事件插件的宿主声明：从业务通知构造事实，不持有 SSE 连接或访问业务存储。
//!
//! 迁移进度：映射框架与各领域映射均已迁出，由对应插件在激活时登记；本模块只保留
//! 传输适配器的宿主声明与公开事件准入目录。

pub(super) use codeagent_plugin_sdk_integration::plugin::public_events::{
    ErasedMapping, PublicEventAdapters, PublicEventAdaptersPlugin,
};
use core_contracts::sse_event::EventAppendError;

pub(super) fn catalog_for(
    mappings: &[ErasedMapping],
) -> Result<codeagent_plugin_sdk_integration::sse_event_bus::PublicEventCatalog, EventAppendError> {
    use codeagent_plugin_sdk_integration::sse_event_bus::{EventVisibility, PublicEventCatalog};
    let catalog = PublicEventCatalog::default();
    // 普通映射和准入目录共用声明，模型增量与直接 Process 发送口另行显式登记。
    for mapping in mappings {
        for event_type in mapping.outputs() {
            catalog.register(*event_type, mapping.visibility())?;
        }
    }
    // 模型分片、工具事件与实时流由 agent-runtime 的注册器映射在激活时登记，
    // 经统一信封路径落盘；事件名就是领域事件名，对外 wire 名称在读侧转换时生成。
    // 此处预登记保持启动期目录完整。
    // `message.part.updated` 仍有 wire 写入方（内核投影与 session 映射）。
    // 第二批（状态、结算、回复认定与排队区）与第一批同口径：领域名落账，wire 名读侧生成。
    for event_type in [
        "agent-runtime/loop.llm_chunk_received",
        "agent-runtime/loop.llm_block_received",
        "agent-runtime/loop.tool_call_completed",
        "agent-runtime/loop.tool_call_progress",
        "agent-runtime/loop.tool_file_edited",
        "agent-runtime/loop.tool_file_watcher_updated",
        "agent-runtime/loop.live_token",
        "agent-runtime/loop.live_tool_phase",
        "agent-runtime/loop.llm_reply_started",
        "agent-runtime/loop.llm_reply_completed",
        "agent-runtime/agent.status_changed",
        "agent-runtime/agent.idle",
        "agent-runtime/agent.completed",
        "agent-runtime/agent.failed",
        "agent-runtime/queue.snapshot",
        "agent-runtime/queue.consumed",
        "message.part.updated",
        "session.hook_execution",
        "session.hook_output",
    ] {
        catalog.register(event_type, EventVisibility::Workspace)?;
    }
    // 进程级四事实。三个宿主直写口已迁统一信封路径：进程级事实带发布方信封落
    // `global_delivery`，全局流一条、每个工作区视图也各能读到（目标 8），目录
    // 可见性随之放开为 WorkspaceOrProcess（与 `EventDelivery::Global` 折算一致）。
    // `global.config.updated` 的发射方在 configuration-and-feature-flags 插件里
    // 仍走旧闭包映射（经 process binding、不带信封），其激活时以 Process 登记
    // 此名；此处预登记必须同值，否则目录冲突会阻断插件激活。待该域按 M9 迁入
    // 统一信封后一并放开。
    catalog.register("global.config.updated", EventVisibility::Process)?;
    for event_type in [
        "providers.refreshed",
        "server.instance.disposed",
        "server.reloaded",
    ] {
        catalog.register(event_type, EventVisibility::WorkspaceOrProcess)?;
    }
    catalog.register(
        codeagent_plugin_sdk_integration::sse_event_bus::CATALOG_UPDATED,
        EventVisibility::WorkspaceOrProcess,
    )?;
    Ok(catalog)
}

#[cfg(test)]
pub(super) fn catalog()
-> Result<codeagent_plugin_sdk_integration::sse_event_bus::PublicEventCatalog, EventAppendError> {
    catalog_for(&[])
}

#[cfg(test)]
#[path = "../../tests/unit/service/public_events/tests.rs"]
mod tests;
