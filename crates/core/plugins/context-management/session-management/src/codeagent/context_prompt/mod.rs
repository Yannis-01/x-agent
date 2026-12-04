//! `context-prompt` 插件的业务实现：系统提示词的组装、按会话的分段缓存、极简模式与 transform 扩展 hook。

mod context_prompt;

pub use context_prompt::ContextPrompt;
