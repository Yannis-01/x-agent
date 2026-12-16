//! 问答对外通知事件的负载。
//!
//! 负载直接使用 `core_wire` 的契约类型：SSE 层原样转发，客户端按契约严格解码，
//! 这里不另声明字段，避免事件与契约出现偏差。

use super::model::{PendingQuestion, PendingQuestionAgent, PendingQuestionTool};
use cordis_plugin_sdk::Event;
pub use core_domain_events::{EventEnvelope, EventVisibility};

/// The source written to the envelope of every `question.*` event.
pub const EVENT_SOURCE: &str = "tool-ask-user";

pub use core_wire::events::question::{
    EventQuestionAskedProperties as QuestionAskedProperties,
    EventQuestionRejectedProperties as QuestionRejectedProperties,
    EventQuestionRepliedProperties as QuestionRepliedProperties, QuestionTool,
};
// 题目与选项的形状只在构造事件时使用；模型输入侧另有同名的 `QuestionOption`，
// 所以不在这里重导出，避免两个类型在同一个命名空间里撞名。
use core_wire::events::question::{QuestionInfo, QuestionOption};

/// 由挂起记录构造 `question.asked` 的负载。
pub(super) fn asked(pending: &PendingQuestion) -> QuestionAskedProperties {
    QuestionAskedProperties {
        id: pending.id.clone(),
        session_id: pending.session_id.clone(),
        questions: pending
            .questions
            .iter()
            .map(|question| QuestionInfo {
                question: question.question.clone(),
                header: question.header.clone(),
                options: question
                    .options
                    .iter()
                    .map(|option| QuestionOption {
                        label: option.label.clone(),
                        description: option.description.clone(),
                        preview: option.preview.clone(),
                    })
                    .collect(),
                multi_select: question.multi_select,
            })
            .collect(),
        tool: pending.tool.as_ref().map(QuestionTool::from),
        agent_id: agent_field(pending.agent.as_ref(), |agent| agent.id.clone()),
        agent_name: agent_field(pending.agent.as_ref(), |agent| agent.name.clone()).flatten(),
        agent_color: agent_field(pending.agent.as_ref(), |agent| agent.color.clone()).flatten(),
    }
}

/// 由挂起记录构造 `question.replied` 的负载。
pub(super) fn replied(
    pending: &PendingQuestion,
    answers: &[Vec<String>],
) -> QuestionRepliedProperties {
    QuestionRepliedProperties {
        session_id: pending.session_id.clone(),
        request_id: pending.id.clone(),
        answers: answers.to_vec(),
    }
}

/// 由挂起记录构造 `question.rejected` 的负载。
pub(super) fn rejected(
    pending: &PendingQuestion,
    reason: Option<&str>,
) -> QuestionRejectedProperties {
    QuestionRejectedProperties {
        session_id: pending.session_id.clone(),
        request_id: pending.id.clone(),
        reason: reason.map(str::to_owned),
    }
}

/// 取子代理的一个可选字段。
fn agent_field<T>(
    agent: Option<&PendingQuestionAgent>,
    pick: impl Fn(&PendingQuestionAgent) -> T,
) -> Option<T> {
    agent.map(pick)
}

impl From<&PendingQuestionTool> for QuestionTool {
    fn from(tool: &PendingQuestionTool) -> Self {
        Self {
            message_id: tool.message_id.clone(),
            call_id: tool.call_id.clone(),
        }
    }
}

/// A `question.*` event carried in the unified envelope. Visibility and source
/// are fixed by the event type; a publisher cannot change them.
///
/// The publisher generates the id and the timestamp and hands both to
/// [`Self::envelope`]; the contract never generates ids or reads process state.
pub trait QuestionEvent: Event<Output = ()> {
    /// Business properties of the event.
    type Properties;

    /// Builds the envelope for an event owned by `session_id`.
    fn envelope(
        event_id: String,
        timestamp: String,
        session_id: &str,
        properties: Self::Properties,
    ) -> EventEnvelope<Self::Properties>;
}

/// Defines a `question.*` notification carried in the unified envelope.
macro_rules! notification {
    ($(#[$meta:meta])* $name:ident => $event:literal, $args:ty) => {
        $(#[$meta])*
        pub struct $name;

        impl Event for $name {
            const NAME: &'static str = $event;
            type Args = EventEnvelope<$args>;
            type Output = ();
        }

        impl QuestionEvent for $name {
            type Properties = $args;

            fn envelope(
                event_id: String,
                timestamp: String,
                session_id: &str,
                properties: Self::Properties,
            ) -> EventEnvelope<Self::Properties> {
                EventEnvelope::new(event_id, $event, timestamp, properties)
                    .with_visibility(EventVisibility::Public)
                    .with_source(EVENT_SOURCE)
                    .with_session_id(session_id)
            }
        }
    };
}

notification!(
    /// 一次提问开始等待用户答复。
    QuestionAsked => "question.asked",
    QuestionAskedProperties
);

notification!(
    /// 用户提交了答案。
    QuestionReplied => "question.replied",
    QuestionRepliedProperties
);

notification!(
    /// 用户拒绝回答，或系统以拒绝收口。
    QuestionRejected => "question.rejected",
    QuestionRejectedProperties
);
