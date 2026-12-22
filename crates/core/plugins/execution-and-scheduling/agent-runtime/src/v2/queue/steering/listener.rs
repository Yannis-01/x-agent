//! 插队输入的收集监听器：处理 `context/attachments/collect` waterfall，把该会话实例残留的
//! 插队输入一次性出队并转成 `steer` 附件。
//!
//! 附件写入会话由上下文插件的注入入口统一完成；这里只负责出队与类型标注，
//! Loop 完全不感知插队语义。

use crate::v2::queue::PromptData;
use agent_runtime_contracts::execution_and_scheduling::AgentError;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
use context_management_contracts::{
    SessionId,
    context::{
        context_attachments::{
            AttachmentCollectPayload, AttachmentCollectPhase, attachment_subtype,
        },
        service::context_attachments::AttachmentCollectEvent,
    },
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use core_contracts::TurnId;
use std::sync::Arc;

/// 注册插队输入的收集监听器。
///
/// `take_steer` 由 Runtime 提供：按会话取出实例残留的插队输入。监听器是全局的，
/// 多个插件代次各自持有自己的实例目录，只有拥有该会话的代次会取到输入。
pub(in crate::v2) fn register<F>(ctx: PluginRunContext, take_steer: F) -> Result<(), AgentError>
where
    F: Fn(&SessionId, &TurnId) -> Vec<Arc<PromptData>> + Send + Sync + 'static,
{
    let take_steer = Arc::new(take_steer);
    ctx.on(
        Listener::<AttachmentCollectEvent>::mapper(move |_, mut payload| {
            let take_steer = Arc::clone(&take_steer);
            async move {
                drain(take_steer.as_ref(), &mut payload);
                Ok(payload)
            }
        })
        .options(ListenerOptions::global()),
    )
    .map_err(|_| AgentError::RuntimeClosed)?;
    Ok(())
}

/// 取出该会话实例残留的插队输入，按受理顺序追加成 `Steer` 附件。
///
/// 只有轮次开始的收集阶段会消费队列：用户输入提交阶段本轮请求还没组装，
/// 组装阶段请求已经定稿，轮次结束则是本轮已经组装完成的请求，都不应该把插队输入提前取走。
fn drain<F>(take_steer: &F, payload: &mut AttachmentCollectPayload)
where
    F: Fn(&SessionId, &TurnId) -> Vec<Arc<PromptData>>,
{
    let AttachmentCollectPhase::TurnStart { turn_id } = &payload.phase else {
        return;
    };
    let inputs = take_steer(&payload.session_id, turn_id);
    if inputs.is_empty() {
        return;
    }
    let taken = inputs.len();
    let agent_id = inputs
        .first()
        .map(|input| input.options.agent_id.as_str())
        .unwrap_or_default()
        .to_owned();
    let submission_ids: Vec<String> = inputs
        .iter()
        .map(|input| input.submission_id.to_string())
        .collect();
    payload.attachments.extend(inputs.into_iter().map(|input| {
        // 插队正文在界面上显示为一条文本片段。
        let mut attachment =
            AttachmentMessage::text(attachment_subtype::STEER, input.prompt.text.clone());
        attachment.head.id.0 = input.submission_id.to_string();
        // Runtime 自己产生的输入（任务通知）标记为 mute：消息照常落盘、仍在会话视图里，
        // 但会话服务不发布 `message/created`，客户端的消息流里不会出现这段文本。
        attachment.with_is_mute(input.is_mute)
    }));
    // 插队生效的证据：本轮装配确实取走了排队输入，它们会随附件写成会话里的附件消息。
    agent_telemetry::event!(
        Debug,
        "steer_input_injected",
        session_id = &payload.session_id
    );
    tracing::debug!(
        target: crate::LOG_TARGET,
        session_id = %payload.session_id,
        agent_id,
        taken,
        submission_ids = ?submission_ids,
        "steer_input_injected"
    );
}
