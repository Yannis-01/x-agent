//! 下一步建议的两层开关之第一层：env（AR-PSG-04）。
//!
//! 开关分两层，**相与**：
//!
//! 1. **env 层**（本模块）：`CODEAGENT3_ENABLE_PROMPT_SUGGESTION`，未设置按启用；
//! 2. **配置层**（[`super::settings`]）：配置服务的 `promptSuggestionEnabled`。
//!
//! 设计稿把两层分属两个函数（`shouldEnablePromptSuggestion` 只判 env、appState 层在
//! `getSuggestionSuppressReason` 首项），净效果相同；Rust 侧把 env 读取收在本模块、配置层读取
//! 收在 [`super::settings`]，生成入口先判 env 再判配置，任一层关闭都返回原因码 `disabled`。

/// 启用下一步建议的环境变量：未设置按启用，falsy（`""` / `0` / `false`）关闭。
pub const ENABLE_PROMPT_SUGGESTION_ENV: &str = "CODEAGENT3_ENABLE_PROMPT_SUGGESTION";

/// 下一步建议的 env 层开关。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SuggestionConfig {
    /// env 层开关：`false` 时整个功能禁用。
    pub enabled: bool,
}

impl SuggestionConfig {
    /// 从进程环境读取开关。
    pub fn from_env() -> Self {
        Self {
            enabled: env_flag(ENABLE_PROMPT_SUGGESTION_ENV),
        }
    }

    /// 显式启用的配置：测试与需要固定行为的调用方使用，不读取进程环境。
    pub const fn enabled() -> Self {
        Self { enabled: true }
    }
}

impl Default for SuggestionConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

/// 按设计稿的 falsy 语义读取开关：未设置按启用，`""` / `0` / `false` 关闭。
fn env_flag(name: &str) -> bool {
    match crate::env_access::ENVIRONMENT.var(name) {
        Ok(value) => !matches!(value.trim(), "" | "0" | "false"),
        Err(_) => true,
    }
}
