//! `steer` 附件的序列化服务。
//!
//! 插队附件以 `steer` 为提供方类型、插队正文为内容写入会话，正文只存这一份。这里登记的
//! 序列化服务把正文转成给模型的消息：一条用户侧文本。界面上的片段由附件消息自带的片段类型
//! 按固定规则得到，不需要登记。

use agent_runtime_contracts::execution_and_scheduling::AgentError;
use context_management_contracts::context::context_attachments::{
    AttachmentSerializeService, attachment_subtype,
};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::{AttachmentMessage, SessionError};
use cordis_plugin_sdk::PluginRunContext;
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};

#[cfg(test)]
#[path = "../../../../tests/unit/v2/queue/steering/serializer.rs"]
mod tests;

/// 为 `steer` 登记序列化服务；没有附件服务时什么也不做。
///
/// 同一提供方类型只允许登记一次：已经登记过说明本进程里另一个代次在负责，不视为错误。
pub(in crate::v2) fn register(ctx: &PluginRunContext) -> Result<(), AgentError> {
    let Ok(attachments) = ctx.get::<ContextAttachmentsService>() else {
        return Ok(());
    };
    let registered = attachments
        .call(|service, _| {
            service.api.register_attachment_serialize_service(
                attachment_subtype::STEER,
                Box::new(SteerSerializer),
            )
        })
        .map_err(|_| AgentError::RuntimeClosed)?;
    match registered {
        Ok(()) | Err(SessionError::InvalidInput(_)) => Ok(()),
        Err(_) => Err(AgentError::ConfigError),
    }
}

/// 插队附件的序列化服务：正文作为一条用户侧文本发给模型；空正文或非字符串内容转换失败，
/// 这条附件不发给模型。
struct SteerSerializer;

impl AttachmentSerializeService for SteerSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let text = attachment.content.as_str().filter(|text| !text.is_empty());
        text.map(|text| AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
        .ok_or_else(|| {
            SessionError::InvalidInput(format!(
                "attachment subtype {:?} has no text content",
                attachment.subtype
            ))
        })
    }
}
