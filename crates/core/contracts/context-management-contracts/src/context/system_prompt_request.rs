//! `prompt_async` 输入里的系统提示词参数如何随输入进入 Runtime、再由 context 插件落地。
//!
//! `system` / `append_system_prompt` 是单次输入的意图，而 `AgentOptions` 是实例级配置：参数放在
//! `AgentOptions::extras` 的约定键下随输入受理，context 插件订阅 `agent-runtime/agent.loop_start`
//! 时从实例上下文读回，调用 `set_system_prompt` / `append_system_prompt` 写进会话上下文。
//! Runtime 在 Loop 启动前等待并行分发完成，因此本次 Run 的首个 Turn 就按新提示词组装。

use serde::{Deserialize, Serialize};

/// 系统提示词参数在 `AgentOptions::extras` 里的键。
pub const SYSTEM_PROMPT_REQUEST_KEY: &str = "codeagent.context.system-prompt-request.v1";

/// 一次输入携带的系统提示词参数；两项各自独立，`None` 表示调用方没有传这一项。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPromptRequest {
    /// 整体替换会话的系统提示词。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// 接在系统提示词末尾的追加段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append: Option<String>,
}

impl SystemPromptRequest {
    /// 两项都没有传：不应写进实例配置，读到时也不触碰会话上下文。
    pub fn is_empty(&self) -> bool {
        self.system.is_none() && self.append.is_none()
    }
}
