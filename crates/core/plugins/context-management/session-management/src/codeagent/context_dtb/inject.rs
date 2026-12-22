//! guidance 的注入：写成 `dtb_guidance` 子类型的附件消息，由 context-attachments 的序列化
//! 服务转成给模型的文本。
//!
//! 不走 hook-management 的 `additionalContext`：指引本身就是会话内容，直接经 `SessionService`
//! 追加到会话；`is_mute=true` 让客户端不把它当成用户输入显示。

use std::sync::Arc;

use context_management_contracts::SessionId;
use context_management_contracts::context::context_attachments::AttachmentSerializeService;
use context_management_contracts::context::service::ContextAttachmentsService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt, Message};
use core_contracts::structured_model::{AdapterMessage, MessageContent, Role};

use super::LOG_TARGET;

/// guidance 附件消息的子类型；序列化服务按它登记。
pub const DTB_GUIDANCE_SUBTYPE: &str = "dtb_guidance";

/// 把 guidance 文本写进会话的注入器。
#[derive(Clone)]
pub struct GuidanceInjector {
    session: Arc<SessionService>,
}

impl GuidanceInjector {
    /// 用会话服务构造。
    pub fn new(session: Arc<SessionService>) -> Self {
        Self { session }
    }

    /// 把一条 guidance 写成附件消息；失败只记 warn，不阻断轮次。
    pub async fn inject(&self, session_id: &SessionId, guidance: &str) {
        if guidance.trim().is_empty() {
            return;
        }
        let message = Message::Attachment(
            AttachmentMessage::text(DTB_GUIDANCE_SUBTYPE, guidance).with_is_mute(true),
        );
        if self
            .session
            .api
            .append_message(session_id, message, None)
            .await
            .is_err()
        {
            agent_telemetry::event!(Warn, "dtb_guidance_write_failed", session_id = &session_id);
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "error.type" = "message_write",
                "dtb_guidance_write_failed"
            );
        }
    }
}

/// `dtb_guidance` 的序列化服务：字符串正文作为一条用户侧文本发给模型。
pub struct DtbGuidanceSerializer;

impl AttachmentSerializeService for DtbGuidanceSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, context_management_contracts::session::SessionError> {
        attachment
            .content
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(|text| AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(text.to_owned()),
            })
            .ok_or_else(|| {
                context_management_contracts::session::SessionError::InvalidInput(
                    "dtb_guidance attachment has no text content".to_owned(),
                )
            })
    }
}

/// 向 context-attachments 登记 guidance 的序列化服务；重复登记视为已就绪。
pub fn register_guidance_serializer(
    attachments: &ContextAttachmentsService,
) -> Result<(), context_management_contracts::session::SessionError> {
    match attachments.api.register_attachment_serialize_service(
        DTB_GUIDANCE_SUBTYPE,
        Box::new(DtbGuidanceSerializer),
    ) {
        Ok(()) => Ok(()),
        Err(error) => {
            // 已登记（例如插件重载）不是失败：序列化服务按子类型全局唯一。
            let message = format!("{error:?}");
            if message.contains("already registered") {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/inject.rs"]
mod tests;
