//! `context-prompt-suggestion` 插件：下一步输入建议。
//!
//! 业务实现分四块：两层开关（[`config`] 的 env 层与 [`settings`] 的配置层）、质量过滤
//! （[`filter`]）与门控 + 旁路生成（[`ContextPromptSuggestion`]）。Cordis 生命周期适配在
//! `src/plugin/codeagent/`，HTTP 端点在 `src/plugin/codeagent/context_prompt_suggestion_http.rs`。

pub mod config;
pub mod filter;
pub mod settings;

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod context_prompt_suggestion;

pub use context_prompt_suggestion::{
    CACHE_COLD_TOKEN_LIMIT, ContextPromptSuggestion, MIN_ASSISTANT_TURNS, PLUGIN_NAME, PROMPT_ID,
    REASON_ABORTED, REASON_CACHE_COLD, REASON_DISABLED, REASON_EARLY_CONVERSATION,
    REASON_LAST_RESPONSE_ERROR, REASON_MODEL_FAILED, REASON_MODEL_TIMEOUT,
    REASON_MODEL_UNAVAILABLE, REASON_NO_CONTEXT, REASON_NO_TEXT, REASON_PLAN_MODE,
    REASON_SESSION_STATE, is_suppressed_reason, retry_once,
};
