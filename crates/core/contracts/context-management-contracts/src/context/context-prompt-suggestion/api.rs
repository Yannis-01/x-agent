//! context-prompt-suggestion 的业务 trait 接口。

use crate::BoxFuture;
use crate::context::context_prompt_suggestion::{PromptSuggestion, SuggestionError};
use crate::{CancellationToken, SessionId};

/// context-prompt-suggestion 的业务接口，生成下一条用户输入建议。
pub trait ContextPromptSuggestionApi: Send + Sync {
    /// 基于会话历史经旁路生成下一条用户输入建议，结果不写对话历史、不破坏前缀缓存。
    ///
    /// # 参数
    /// - `session_id`：目标会话 ID，根据其历史生成建议。
    /// - `signal`：取消令牌；入口先做一次预检、模型返回后再做一次二次检查，任一时刻已取消都
    ///   返回 `Err(SuggestionError("aborted"))`（不计失败），`None` 时不可中止。HTTP 端点传
    ///   `None`：客户端断开由宿主框架取消请求任务，不需要插件自带令牌。
    ///
    /// # 返回值
    /// `Ok`：`text` 为经质量过滤的建议文本，`prompt_id` 为建议变体标识（`user_intent` 或
    /// `stated_intent`），`generation_request_id` 为生成请求 ID（用于遥测关联）。
    /// `Err`：门控未过（assistant 轮次少于 2、末条为 API 错误、缓存已冷、处于计划模式等状态、
    /// 已中止）、功能禁用、LLM 失败、生成结果为空或被过滤、会话状态异常，携带原因。
    fn suggest_next<'a>(
        &'a self,
        session_id: &'a SessionId,
        signal: Option<CancellationToken>,
    ) -> BoxFuture<'a, Result<PromptSuggestion, SuggestionError>>;
}
