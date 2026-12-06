//! 问答对外通知事件的负载。
//!
//! 字段名与 `core_wire` 的 `question.asked` / `question.replied` / `question.rejected`
//! 保持一致：SSE 层原样转发，客户端不需要第二套字段名。

use super::model::{PendingQuestion, PendingQuestionAgent, PendingQuestionTool};
use cordis_plugin_sdk::Event;
use serde::Serialize;

/// 事件时间戳：从 Unix 纪元起经过的微秒数。
pub type EventTimestamp = u64;

/// `question.asked`：一次提问开始等待用户答复。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QuestionAskedProperties {
    /// 事件时间戳，微秒。
    pub timestamp: EventTimestamp,
    /// 问答请求 ID，也是回复与拒绝路径里的 `requestID`。
    pub id: String,
    /// 所属会话。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// 被提问的题目。
    pub questions: Vec<QuestionInfo>,
    /// 触发本次提问的模型消息与工具调用。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<QuestionTool>,
    /// 子代理 ID，主代理提问时省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// 子代理显示名。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// 子代理显示颜色。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_color: Option<String>,
}

/// `question.replied`：用户提交了答案。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QuestionRepliedProperties {
    /// 事件时间戳，微秒。
    pub timestamp: EventTimestamp,
    /// 所属会话。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// 问答请求 ID。
    #[serde(rename = "requestID")]
    pub request_id: String,
    /// 按题目顺序排列的答案；多选为多个元素，跳过该题为空数组。
    pub answers: Vec<Vec<String>>,
}

/// `question.rejected`：用户拒绝回答，或系统以拒绝收口。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QuestionRejectedProperties {
    /// 事件时间戳，微秒。
    pub timestamp: EventTimestamp,
    /// 所属会话。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// 问答请求 ID。
    #[serde(rename = "requestID")]
    pub request_id: String,
    /// 拒绝原因，用户直接拒绝时省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 一道题目的对外形状。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QuestionInfo {
    /// 问题正文。
    pub question: String,
    /// 问题标题。
    pub header: String,
    /// 候选选项。
    pub options: Vec<QuestionOptionInfo>,
    /// 是否允许多选。
    #[serde(rename = "multiSelect", skip_serializing_if = "Option::is_none")]
    pub multi_select: Option<bool>,
}

/// 一个候选选项的对外形状。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QuestionOptionInfo {
    /// 选项标签，答复时原样回传。
    pub label: String,
    /// 选项说明。
    pub description: String,
    /// 选项预览，一段受限的 HTML 片段。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// 触发提问的模型消息与工具调用标识。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QuestionTool {
    /// 触发本次提问的模型消息 ID。
    #[serde(rename = "messageID")]
    pub message_id: String,
    /// 触发本次提问的工具调用 ID。
    #[serde(rename = "callID")]
    pub call_id: String,
}

/// 由挂起记录构造 `question.asked` 的负载。
pub(super) fn asked(
    pending: &PendingQuestion,
    timestamp: EventTimestamp,
) -> QuestionAskedProperties {
    QuestionAskedProperties {
        timestamp,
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
                    .map(|option| QuestionOptionInfo {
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
    timestamp: EventTimestamp,
) -> QuestionRepliedProperties {
    QuestionRepliedProperties {
        timestamp,
        session_id: pending.session_id.clone(),
        request_id: pending.id.clone(),
        answers: answers.to_vec(),
    }
}

/// 由挂起记录构造 `question.rejected` 的负载。
pub(super) fn rejected(
    pending: &PendingQuestion,
    reason: Option<&str>,
    timestamp: EventTimestamp,
) -> QuestionRejectedProperties {
    QuestionRejectedProperties {
        timestamp,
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

/// 一次提问开始等待用户答复。
pub struct QuestionAsked;
impl Event for QuestionAsked {
    const NAME: &'static str = "question.asked";
    type Args = QuestionAskedProperties;
    type Output = ();
}

/// 用户提交了答案。
pub struct QuestionReplied;
impl Event for QuestionReplied {
    const NAME: &'static str = "question.replied";
    type Args = QuestionRepliedProperties;
    type Output = ();
}

/// 用户拒绝回答，或系统以拒绝收口。
pub struct QuestionRejected;
impl Event for QuestionRejected {
    const NAME: &'static str = "question.rejected";
    type Args = QuestionRejectedProperties;
    type Output = ();
}
