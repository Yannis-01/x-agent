//! 向用户提问这一组事件的公开投影。
//!
//! 问答状态只存在于进程内的挂起表，事件直接来自本插件，不经过会话存储；
//! 这里只按事件的会话标识选择通知范围，载荷沿用契约的 snake_case 字段名。

use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use cordis_plugin_sdk::PluginRunContext;

use crate::question::{QuestionAsked, QuestionRejected, QuestionReplied};

/// 在插件激活时登记问答三事件；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    fn notification<E>(
        event_type: &'static str,
        session_id: String,
        payload: serde_json::Value,
    ) -> Option<Notification>
    where
        E: cordis_plugin_sdk::Event<Output = ()>,
    {
        let scope = NotificationScope::Session { session_id };
        Some(Notification {
            event_type,
            scope,
            parent_session_id: None,
            payload,
        })
    }
    let asked = EventMapping::<QuestionAsked>::new(
        "question_asked",
        &["question.asked"],
        EventVisibility::Workspace,
        move |properties| {
            notification::<QuestionAsked>(
                "question.asked",
                properties.session_id.clone(),
                serde_json::to_value(properties).ok()?,
            )
        },
    )
    .into();
    let replied = EventMapping::<QuestionReplied>::new(
        "question_replied",
        &["question.replied"],
        EventVisibility::Workspace,
        move |properties| {
            notification::<QuestionReplied>(
                "question.replied",
                properties.session_id.clone(),
                serde_json::to_value(properties).ok()?,
            )
        },
    )
    .into();
    let rejected = EventMapping::<QuestionRejected>::new(
        "question_rejected",
        &["question.rejected"],
        EventVisibility::Workspace,
        move |properties| {
            notification::<QuestionRejected>(
                "question.rejected",
                properties.session_id.clone(),
                serde_json::to_value(properties).ok()?,
            )
        },
    )
    .into();
    vec![asked, replied, rejected]
}
