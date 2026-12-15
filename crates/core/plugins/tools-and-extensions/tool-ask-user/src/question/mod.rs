//! `AskUserQuestion` 内置工具。
//!
//! 模块边界：
//! - [`model`] 定义模型参数、规范结果与挂起记录；
//! - [`validate`] 实现设计规定的五项校验，且一定发生在权限确认之前；
//! - [`store`] 维护进程内的挂起表，保证同轮单例与一次性消费；
//! - [`events`] 定义对外通知事件的负载；
//! - [`tool`] 把三者串成一次提问，并以工具运行时的定义对外注册。
//!
//! 这个工具是只读的、不切换权限模式、不缓存作答。权限确认不在这里实现：工具声明为
//! 只读后，计划模式的放行与其余模式的确认由权限插件按运行时规则统一处理。

mod events;
mod model;
mod store;
mod tool;
mod validate;

pub use events::{
    EVENT_SOURCE, EventTimestamp, QuestionAsked, QuestionAskedProperties, QuestionEvent,
    QuestionInfo, QuestionOptionInfo, QuestionRejected, QuestionRejectedProperties,
    QuestionReplied, QuestionRepliedProperties, QuestionTool,
};
pub use model::{
    ASK_USER_QUESTION_DESCRIPTION, ASK_USER_QUESTION_SEARCH_HINT, ASK_USER_QUESTION_TOOL_NAME,
    AskUserQuestionInput, AskUserQuestionOutput, MAX_QUESTIONS, MIN_QUESTIONS, PendingQuestion,
    PendingQuestionAgent, PendingQuestionTool, Question, QuestionAnswer, QuestionOption,
    QuestionResultMetadata, QuestionToolResult,
};
pub use store::{PendingQuestionStore, QuestionDecision, QuestionStoreError};
pub use tool::{
    AskRequest, AskUserQuestionOutcome, AskUserQuestionTool, CANCELLED_REASON, DECLINED_REASON,
    NoopQuestionEvents, QuestionEvents, QuestionOrigin, QuestionToolError, TIMEOUT_REASON, finish,
    option_labels, project_wire_answers,
};
pub use validate::{PreviewViolation, QuestionValidationError, validate};
