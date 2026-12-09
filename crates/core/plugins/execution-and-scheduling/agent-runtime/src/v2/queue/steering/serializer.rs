//! `Steer` 附件的序列化。
//!
//! 上下文插件的注入入口把收集到的附件写成会话消息，模型接入层只接受文本内容；
//! 这里把插队正文序列化成一条用户侧文本消息（消息类别仍是附件，表明它来自请求级
//! 附件段而不是用户主动输入）。Runtime 自己产生的输入（任务通知）正文相同，但消息标记
//! `is_mute`：会话服务不广播它的消息事件，客户端不会把它当用户说过的话。

use super::SteerInput;
use agent_runtime_contracts::execution_and_scheduling::AgentError;
use context_management_contracts::{
    context::context_attachments::{Attachment, AttachmentSerializeService, AttachmentType},
    context::service::context_attachments::ContextAttachmentsService,
    session::{Message, MessageBlock, MessageId, MessageKind, MessageRole, SessionError},
};
use cordis_plugin_sdk::PluginRunContext;
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "../../../../tests/unit/v2/queue/steering/serializer.rs"]
mod tests;

/// 为 `Steer` 登记序列化服务；没有附件服务时什么也不做。
///
/// 同一类型只允许登记一次：已经登记过说明本进程里另一个代次在负责，不视为错误。
pub(in crate::v2) fn register(ctx: &PluginRunContext) -> Result<(), AgentError> {
    let Ok(attachments) = ctx.get::<ContextAttachmentsService>() else {
        return Ok(());
    };
    let registered = attachments
        .call(|service, _| {
            service.api.register_attachment_serialize_service(
                AttachmentType::Steer,
                Box::new(SteerSerializer),
            )
        })
        .map_err(|_| AgentError::RuntimeClosed)?;
    match registered {
        Ok(()) | Err(SessionError::InvalidInput(_)) => Ok(()),
        Err(_) => Err(AgentError::ConfigError),
    }
}

/// 插队输入的序列化实现。
struct SteerSerializer;

impl AttachmentSerializeService for SteerSerializer {
    fn serialize_attachment(&self, attachment: &Attachment) -> Result<Message, SessionError> {
        let input = attachment
            .content
            .downcast_ref::<SteerInput>()
            .ok_or_else(|| {
                SessionError::InvalidInput("steer input must be a steer payload".into())
            })?;
        Ok(Message {
            id: MessageId(String::new()),
            uuid: String::new(),
            role: MessageRole::User,
            kind: MessageKind::Attachment,
            content: vec![MessageBlock::Text(input.text.clone())],
            timestamp: String::new(),
            model_response_id: None,
            usage: None,
            synthesized: false,
            is_api_error: false,
            stop_reason: None,
            is_persist: true,
            // Runtime 自己产生的输入标记为 mute：消息照常落盘、仍在会话视图里，但会话服务
            // 不广播 `message/created`，客户端的消息流里不会出现这段文本。
            is_mute: input.is_mute,
            meta: BTreeMap::new(),
        })
    }
}
