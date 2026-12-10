//! 工具进度：订阅工具运行时的 `tool.execute.progress`，为前台 shell 等长命令发布
//! `session.next.tool.progress`。
//!
//! 进度由工具体在执行期间上报，运行时按间隔合并后发出通知。Loop 在调用开始时把
//! 调用在模型回复里的位置登记到共享表；这里按调用编号回查，取到消息和作用域后，
//! 沿用工具完成事件同一条公开通道保存事件。
//!
//! 监听器是全局的：一次进度通知只对应一个正在执行的调用，按编号查表即可路由，
//! 查不到时说明调用不属于本代次或已经结束，直接忽略。

use super::*;
use cordis_plugin_sdk::{Listener, ListenerOptions};
use tool_execution_contracts::ToolProgressEvent;

/// 注册工具进度监听器；监听句柄由本插件代次持有，代次退役时随上下文撤销。
pub(in crate::v2) fn register<F>(
    ctx: PluginRunContext,
    sites: Arc<crate::v2::loop_runtime::ToolProgressSites>,
) -> Result<(), AgentError>
where
    F: LoopFactory + 'static,
    F::Handle: 'static,
{
    ctx.on(
        Listener::<ToolProgressEvent>::observer_sync(move |_, notice| {
            let Some(site) = sites.get(notice.call_id.as_str()) else {
                return Ok(());
            };
            let Some(fields) = progress_fields(&notice.progress.delta) else {
                return Ok(());
            };
            let Some(scope) = site.scope.as_ref() else {
                return Ok(());
            };
            publish_progress(scope, &site, notice.call_id.as_str(), fields);
            Ok(())
        })
        .options(ListenerOptions::global()),
    )
    .map_err(|_| AgentError::RuntimeClosed)?;
    Ok(())
}

/// 进度载荷里由工具给出的五个字段；缺少或类型不符时不发布。
fn progress_fields(delta: &serde_json::Value) -> Option<ProgressFields> {
    Some(ProgressFields {
        output: delta.get("output")?.as_str()?.to_owned(),
        full_output: delta.get("fullOutput")?.as_str()?.to_owned(),
        elapsed_time: delta.get("elapsedTime")?.as_f64()?,
        line_count: delta.get("lineCount")?.as_u64()?,
        byte_count: delta.get("byteCount")?.as_u64()?,
    })
}

struct ProgressFields {
    output: String,
    full_output: String,
    elapsed_time: f64,
    line_count: u64,
    byte_count: u64,
}

/// 沿用工具完成事件的保存路径：投影由宿主提供，在进度所属的工具作用域内保存。
fn publish_progress(
    scope: &core_runtime_services::event_scopes::EventScopeBinding,
    site: &crate::v2::loop_runtime::ToolProgressSite,
    call_id: &str,
    fields: ProgressFields,
) {
    crate::v2::loop_runtime::publish_public_event(
        Some(scope),
        &site.cancellation,
        &site.context,
        core_runtime_services::runtime_public_events::RuntimePublicEvent::ToolProgress(
            core_runtime_services::runtime_public_events::ToolCallProgress {
                session_id: site.session_id.clone(),
                message_id: site.message_id.clone(),
                call_id: call_id.to_owned(),
                output: fields.output,
                full_output: fields.full_output,
                elapsed_time: fields.elapsed_time,
                line_count: fields.line_count,
                byte_count: fields.byte_count,
            },
        ),
    );
}
