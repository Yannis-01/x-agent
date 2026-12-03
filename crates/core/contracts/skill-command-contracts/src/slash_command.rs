//! 斜杠命令抽象层：一个由其他插件向其注册命令的注册表。
//!
//! 注册表从不硬编码命令。功能插件（skill、command、MCP 等）在各自的 `apply`
//! 阶段查找该 Service 并注册自己的 handler。斜杠命令直接在宿主上执行，除非
//! handler 明确转发，否则不会产生模型消息。

use std::{future::Future, pin::Pin};

/// 命令名由小写字母、数字、`-`、`_` 或 `:` 组成，不含前导斜杠（如 `skills`、
/// `review-rule`、`team:fix`）。`:` 是文件型命令资产使用的命名空间分隔符。
/// 别名遵循同一规则。
pub fn valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '-'
                || character == '_'
                || character == ':'
        })
}

/// 一条可调用的斜杠命令。handler 接收命令名之后的原始文本，返回结果交给
/// 调用方展示。
///
/// 使用装箱 Future 使该 trait 支持 dyn，注册表才能持有多个插件贡献的
/// `Arc<dyn SlashCommandHandler>`。
pub trait SlashCommandHandler: Send + Sync + 'static {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>;
}

/// 一次调用的身份信息和取消令牌。handler 不得在调用结束后继续持有该上下文。
pub struct SlashCommandContext<'a> {
    pub session_id: Option<&'a str>,
    pub cancellation: core_contracts::CancellationToken,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SlashCommandResult {
    /// 直接展示给用户的文本；不会发送给模型。
    Text(String),
    /// 作为用户 Turn 提交给模型的内容，效果等同于用户手动输入。文件型提示词
    /// 资产使用它，使 `/team:fix 42` 的行为等同于粘贴渲染后的提示词。
    Submit(String),
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SlashCommandError {
    #[error("command /{0} is not registered")]
    Unknown(String),
    #[error("command name {0:?} is invalid")]
    InvalidName(String),
    #[error("command /{0} is already registered")]
    Conflict(String),
    #[error("command /{0} produced an invalid argument: {1}")]
    InvalidArgument(String, String),
    #[error("command /{0} failed: {1}")]
    Failed(String, String),
}
