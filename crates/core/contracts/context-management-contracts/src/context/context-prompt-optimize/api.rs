//! context-prompt-optimize 的业务 trait 接口。

use crate::context::context_prompt_optimize::OptimizeError;
use crate::{BoxFuture, SessionId};

/// context-prompt-optimize 的业务接口，改写用户提示词。
///
/// 优化要等小模型回复，因此接口返回 [`BoxFuture`]（与 `SessionApi::agentic_session_search`
/// 同一写法）：同步签名无法调用异步模型服务。
pub trait ContextPromptOptimizeApi: Send + Sync {
    /// 经小模型改写用户提示词：斜杠前缀原样保留，占位符与 @ 引用缺失时拼回结果尾部；纯旁路，不写会话状态与历史。
    /// # 参数
    /// - `prompt`：用户输入的原始提示词，可含斜杠命令前缀、占位符与 @ 引用。
    /// - `conversation_context`：供改写参考的对话上下文；`None` 时不带上下文。
    /// - `session_id`：调用所针对的会话；`Some` 时按该会话的工作目录与会话模型解析改写上下文，
    ///   `None` 时退回进程当前目录与部署默认模型。旁路语义不变：不写会话历史与缓存。
    /// # 返回值
    /// `Ok`：改写后的文本；纯斜杠命令（无后续内容）不交模型，原样返回输入。
    /// `Err(OptimizeError::OutputTooLong)`：优化结果超出长度上限，不截断，`original` 为原输入；`Err(OptimizeError::Api)`：空输入、小模型 API 失败或返回空响应，`message` 为可选的错误说明，调用方自行回退原输入。
    fn optimize_prompt<'a>(
        &'a self,
        prompt: &'a str,
        conversation_context: Option<&'a str>,
        session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<String, OptimizeError>>;
}
