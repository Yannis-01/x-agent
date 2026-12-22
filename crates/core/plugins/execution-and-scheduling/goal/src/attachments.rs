//! goal 上下文附件：第一轮 Run 的模型侧上下文。

use context_management_contracts::context::context_attachments::AttachmentSerializeService;
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::{AttachmentMessage, SessionError};
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};

/// goal 上下文附件的提供方类型。
pub const GOAL_CONTEXT: &str = "goal_context";

/// 为 goal 上下文附件登记序列化服务；同一类型已登记时按幂等处理。
///
/// 附件服务由宿主按需挂载，goal 插件不把它作为必需依赖。序列化器跨代次保存在附件服务
/// 实例里，第二代遇到“已登记”说明同一运行时里已有实例负责，不视为装配失败。
pub fn register_goal_context_serializer(attachments: &ContextAttachmentsService) {
    let kind = match attachments
        .api
        .register_attachment_serialize_service(GOAL_CONTEXT, Box::new(GoalContextSerializer))
    {
        Ok(()) | Err(SessionError::InvalidInput(_)) => return,
        Err(SessionError::AlreadyExists) => "already_exists",
        Err(SessionError::NotFound) => "not_found",
        Err(SessionError::StaleRevision { .. }) => "stale_revision",
        Err(SessionError::PersistenceDisabled) => "persistence_disabled",
        Err(SessionError::PersistenceFenced) => "persistence_fenced",
        Err(SessionError::FileAlreadyExists(_)) => "file_already_exists",
        Err(SessionError::Transcript(_)) => "transcript",
        Err(SessionError::CloseIncomplete(_)) => "close_incomplete",
        Err(SessionError::Internal(_)) => "internal",
    };
    agent_telemetry::event!(Warn, "goal_context_serializer_registration_failed");
    tracing::warn!(target: "goal", { "error.type" = kind }, "goal_context_serializer_registration_failed");
}

/// 把附件正文作为一条用户侧文本消息交给模型；空或非字符串内容转换失败。
struct GoalContextSerializer;

impl AttachmentSerializeService for GoalContextSerializer {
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
