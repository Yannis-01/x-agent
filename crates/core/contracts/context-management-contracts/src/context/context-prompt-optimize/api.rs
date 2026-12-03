//! context-prompt-optimize 的业务 trait 接口。

use crate::context::context_prompt_optimize::OptimizeError;

/// context-prompt-optimize 的业务接口，改写用户提示词。
pub trait ContextPromptOptimizeApi: Send + Sync {
    /// 经小模型改写用户提示词：斜杠前缀原样保留，占位符与 @ 引用缺失时拼回结果尾部；纯旁路，不写会话状态与历史。
    /// # 参数
    /// - `prompt`：用户输入的原始提示词，可含斜杠命令前缀、占位符与 @ 引用。
    /// - `conversation_context`：供改写参考的对话上下文；`None` 时不带上下文。
    /// # 返回值
    /// `Ok`：改写后的文本；纯斜杠命令（无后续内容）不交模型，原样返回输入。
    /// `Err(OptimizeError::OutputTooLong)`：优化结果超出长度上限，不截断，`original` 为原输入；`Err(OptimizeError::Api)`：空输入、小模型 API 失败或返回空响应，`message` 为可选的错误说明，调用方自行回退原输入。
    fn optimize_prompt(
        &self,
        prompt: &str,
        conversation_context: Option<&str>,
    ) -> Result<String, OptimizeError>;
}
