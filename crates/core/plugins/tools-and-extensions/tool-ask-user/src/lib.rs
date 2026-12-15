//! `tool_ask_user` L2 plugin: the `AskUserQuestion` built-in tool.
//!
//! The tool asks the user one or more structured multiple-choice questions and
//! hands the answers back to the model. It is declared as a read-only,
//! concurrency-safe definition on the shared
//! [`tool_execution_contracts::ToolRuntimeService`]; pending questions live in a
//! process-local store and are settled through the `question.reply` and
//! `question.reject` operations.

mod descriptor;
mod http;
mod plugin;
mod question;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use http::HTTP_ROUTES;
pub use plugin::{
    AskUserQuestionConfig, AskUserQuestionService, AskUserQuestionToolPlugin, Factory,
};
pub use question::{
    ASK_USER_QUESTION_DESCRIPTION, ASK_USER_QUESTION_SEARCH_HINT, ASK_USER_QUESTION_TOOL_NAME,
    AskRequest, AskUserQuestionInput, AskUserQuestionOutcome, AskUserQuestionOutput,
    AskUserQuestionTool, CANCELLED_REASON, DECLINED_REASON, EVENT_SOURCE, EventTimestamp,
    MAX_QUESTIONS, MIN_QUESTIONS, NoopQuestionEvents, PendingQuestion, PendingQuestionAgent,
    PendingQuestionStore, PendingQuestionTool, PreviewViolation, Question, QuestionAnswer,
    QuestionAsked, QuestionAskedProperties, QuestionDecision, QuestionEvent, QuestionEvents,
    QuestionInfo, QuestionOption, QuestionOptionInfo, QuestionOrigin, QuestionRejected,
    QuestionRejectedProperties, QuestionReplied, QuestionRepliedProperties, QuestionResultMetadata,
    QuestionStoreError, QuestionTool, QuestionToolError, QuestionToolResult,
    QuestionValidationError, TIMEOUT_REASON, finish, option_labels, project_wire_answers, validate,
};
