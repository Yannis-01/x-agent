//! `AskUserQuestion` 的输入、输出与挂起记录。
//!
//! 输入形状与 `core_wire::events::question` 的 `QuestionInfo` 保持一致：模型只提交
//! 题面、短标题和候选项，内核据此渲染问答卡片。输出是模型可见的规范化结果，
//! 其中 `answers` 以题面文本为键，多选答案以英文逗号连接。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 工具名。模型、HTTP 与事件三处必须逐字一致。
pub const ASK_USER_QUESTION_TOOL_NAME: &str = "AskUserQuestion";

/// 面向模型的工具描述。
pub const ASK_USER_QUESTION_DESCRIPTION: &str = "Pose a question to the user mid-execution when different answers would materially change the result. \
    Do not ask about things you can decide yourself; only ask when the answer resolves genuine ambiguity \
    or weighs materially different directions.\n\n\
    Input:\n\
    - questions: one to ten questions, each with a short header, the question text, and its options\n\
    - options: the candidate answers, each with a label and a description\n\
    - multiSelect (optional): allow several answers for one question; defaults to false\n\n\
    Use this tool before finalizing an approach when clarifying requirements or choosing between directions.";

/// 工具检索提示（设计里的 `searchHint`）。
///
/// 上游的工具运行时目前只承载名称、描述和参数 schema，还没有延迟加载索引；这条
/// 提示先作为工具元数据保留，等运行时支持检索时直接接入。
pub const ASK_USER_QUESTION_SEARCH_HINT: &str = "prompt the user with a multiple-choice question";

/// 单次调用允许的题量上限。
pub const MAX_QUESTIONS: usize = 10;

/// 单次调用允许的题量下限。
pub const MIN_QUESTIONS: usize = 1;

/// 模型提交的一次提问。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskUserQuestionInput {
    /// 本次要问的题，顺序即答案顺序。
    pub questions: Vec<Question>,
}

impl AskUserQuestionInput {
    /// 分类器投影：各题题面以 `" | "` 连接。
    ///
    /// 只用于让分类器判断“这次调用在问什么”，不携带候选项与预览，避免把用户
    /// 可见的长文本带进分类输入。
    pub fn classifier_projection(&self) -> String {
        self.questions
            .iter()
            .map(|question| question.question.as_str())
            .collect::<Vec<_>>()
            .join(" | ")
    }
}

/// 单道题。
///
/// 题面文本在一次调用内必须唯一，作为 `answers` 的键；候选项 label 在同一道题内
/// 必须唯一，作为答案值的取值域。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    /// 题面，同时是答案的键。
    pub question: String,
    /// 卡片上的短标题。
    pub header: String,
    /// 候选项，至少一个。
    pub options: Vec<QuestionOption>,
    /// 是否允许多选，缺省为 false。
    #[serde(
        rename = "multiSelect",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub multi_select: Option<bool>,
    /// 题级 HTML 预览。设计允许但当前不下发，仅参与格式校验。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// 单个候选项。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionOption {
    /// 选项文本，题内唯一。
    pub label: String,
    /// 选项说明。
    pub description: String,
    /// 选项级 HTML 预览，可含标签片段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

impl Question {
    /// 是否为多选题。缺省按单选题处理。
    pub fn is_multi_select(&self) -> bool {
        self.multi_select.unwrap_or(false)
    }
}

/// 用户对一道题的回答。
///
/// `selected` 是选中的 label 列表；`custom` 是用户自行输入的自由文本。两者同时为空
/// 表示用户跳过了这道题——跳过不会让该题从结果里消失。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionAnswer {
    /// 选中的候选项 label；单选也用它，多选按点击顺序排列。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
    /// 用户自行输入的自由文本；没有输入时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<String>,
}

impl QuestionAnswer {
    /// 是否表示“跳过这题”。
    pub fn is_skipped(&self) -> bool {
        self.selected.is_empty() && self.custom.as_deref().unwrap_or_default().trim().is_empty()
    }

    /// 摊平成写入 `answers` 的字符串：多选以英文逗号连接，自由文本单独成值。
    pub fn joined(&self) -> String {
        let mut parts = self.selected.clone();
        if let Some(custom) = self.custom.as_deref().map(str::trim)
            && !custom.is_empty()
        {
            parts.push(custom.to_owned());
        }
        parts.join(",")
    }

    /// 投影成 `question.replied` 事件负载里的那一组答案。
    ///
    /// 契约规定事件答案是逐题的字符串数组：多选为多个元素，自由文本作为其中一个
    /// 元素，跳过为空数组。
    pub fn wire(&self) -> Vec<String> {
        let mut values = self.selected.clone();
        if let Some(custom) = self.custom.as_deref().map(str::trim)
            && !custom.is_empty()
        {
            values.push(custom.to_owned());
        }
        values
    }
}

/// 工具返回给模型的规范化结果。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskUserQuestionOutput {
    /// 回显被提问的题目，保证模型不必回忆自己的输入。
    pub questions: Vec<Question>,
    /// 题面 -> 答案串。跳过题为空串，且仍然存在。
    pub answers: BTreeMap<String, String>,
    /// 逐题附加标注，只有用户填写自由文本的题才出现。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
}

impl AskUserQuestionOutput {
    /// 由题目与逐题回答构造模型可见结果。
    pub fn assemble(questions: &[Question], answers: &[QuestionAnswer]) -> Self {
        let mut by_question = BTreeMap::new();
        let mut annotations = BTreeMap::new();
        for (question, answer) in questions.iter().zip(answers) {
            by_question.insert(question.question.clone(), answer.joined());
            if let Some(custom) = answer.custom.as_deref().map(str::trim)
                && !custom.is_empty()
            {
                annotations.insert(question.question.clone(), custom.to_owned());
            }
        }
        Self {
            questions: questions.to_vec(),
            answers: by_question,
            annotations,
        }
    }

    /// 逐题呈现 `问题 → 答案` 的转录文本。
    ///
    /// 空答案题**不隐藏**：模型需要知道用户跳过了哪一题，而不是以为整道题不存在。
    /// 附加标注紧跟在对应题目后面，避免用户在自由输入里写的内容被丢掉。
    pub fn render(&self) -> String {
        let mut lines = Vec::with_capacity(self.questions.len() * 2);
        for question in &self.questions {
            let answer = self
                .answers
                .get(&question.question)
                .map(String::as_str)
                .unwrap_or_default();
            lines.push(format!("问：{}", question.question));
            lines.push(format!("答：{answer}"));
            if let Some(annotation) = self.annotations.get(&question.question) {
                lines.push(format!("标注：{annotation}"));
            }
        }
        lines.join("\n")
    }

    /// 结果的元数据投影。
    ///
    /// `answers` 与 `annotations` 是元数据资产：它们要随工具结果进入 metadata 供
    /// SDK 历史与会话导出读取，不能只作为展示文本存在。
    pub fn metadata(&self) -> QuestionResultMetadata {
        QuestionResultMetadata {
            answers: self.answers.clone(),
            annotations: self.annotations.clone(),
        }
    }
}

/// 随工具结果回传的元数据。
///
/// 这是 SDK 历史、会话导出与外部适配器读取“用户到底答了什么”的唯一结构化来源，
/// 因此字段与工具输出保持同一套语义：题面文本为键，多选以逗号连接。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionResultMetadata {
    /// 题面 → 答案串。跳过的题为空串，仍然出现。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: BTreeMap<String, String>,
    /// 逐题附加标注，只有填写过自由文本的题才出现。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
}

/// 一次提问的完整工具结果：内容与元数据一起返回。
///
/// 内核的工具结果同时携带内容与 metadata，而 `answers` / `annotations` 属于后者的
/// 资产。这个类型把二者绑定在一起，调用方没有办法只拿走内容而丢掉答案元数据；
/// 等工具结果协议把 metadata 字段接出来后，直接把 [`Self::metadata`] 交给工具结果
/// 即可，不需要改动任何调用方。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionToolResult {
    /// 模型可见的规范化结果。
    pub content: AskUserQuestionOutput,
    /// 随结果回传、供历史与导出读取的元数据。
    pub metadata: QuestionResultMetadata,
}

impl QuestionToolResult {
    /// 由题目与逐题回答构造完整结果。
    pub fn assemble(questions: &[Question], answers: &[QuestionAnswer]) -> Self {
        let content = AskUserQuestionOutput::assemble(questions, answers);
        Self {
            metadata: content.metadata(),
            content,
        }
    }
}

/// 一次提问在挂起表里的完整记录。
///
/// 这份记录是 HTTP 列表、回复和 SSE 事件的共同事实来源：`id` 既是回复路径参数，
/// 也是 `question.asked` 的 `properties.id`。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingQuestion {
    /// 问答请求 ID。
    pub id: String,
    /// 所属会话。
    pub session_id: String,
    /// 所属工作目录，用于事件按目录过滤。
    pub directory: String,
    /// 资源所有者，用于归属校验。
    pub owner_id: String,
    /// 被提问的题目。
    pub questions: Vec<Question>,
    /// 触发本次提问的模型消息与工具调用。
    pub tool: Option<PendingQuestionTool>,
    /// 子代理来源信息，主代理为 `None`。
    pub agent: Option<PendingQuestionAgent>,
    /// 发起该问题的轮次。
    pub turn_id: Option<String>,
}

impl PendingQuestion {
    /// 是否属于调用方指定的工作目录。
    ///
    /// 列表、答复与拒绝共用同一个收敛维度：请求不带目录时匹配全部，带了目录时
    /// 只匹配该目录下的提问，避免同一所有者在别的目录留下的卡片被误关。
    pub fn in_directory(&self, directory: Option<&str>) -> bool {
        directory.is_none_or(|path| self.directory == path)
    }
}

/// 触发提问的模型消息与工具调用标识。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingQuestionTool {
    /// 触发本次提问的模型消息 ID。
    pub message_id: String,
    /// 触发本次提问的工具调用 ID，用于把答复回填到正确的位置。
    pub call_id: String,
}

/// 子代理来源信息。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingQuestionAgent {
    /// 子代理 ID。
    pub id: String,
    /// 子代理展示名；未命名时为 `None`。
    pub name: Option<String>,
    /// 子代理在界面上的配色标识；未指定时为 `None`。
    pub color: Option<String>,
}

#[cfg(test)]
#[path = "../../tests/unit/question/model/tests.rs"]
mod tests;
