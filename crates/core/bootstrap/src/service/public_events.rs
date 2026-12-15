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
    // 模型分片由总线在接收侧监听类型化领域事件写入；工具进度与文件变更仍由运行时
    // 投影直接写入。两者都不经业务映射，需在此显式登记。
    for event_type in [
        "message.part.delta",
        "message.part.updated",
        "session.next.tool.progress",
        "file.edited",
        "file.watcher.updated",
        "session.hook_execution",
        "session.hook_output",
    ] {
        catalog.register(event_type, EventVisibility::Workspace)?;
    }
    for event_type in [
        "global.config.updated",
        "providers.refreshed",
        "server.instance.disposed",
        "server.reloaded",
    ] {
        catalog.register(event_type, EventVisibility::Process)?;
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
