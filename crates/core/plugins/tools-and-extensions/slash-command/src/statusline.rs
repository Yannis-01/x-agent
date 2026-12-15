//! 内置命令 `/statusline`：请 `statusline-setup` 子代理协助用户配置状态栏。
//!
//! 命令把用户的请求作为一轮输入提交给模型，并要求模型通过 `Agent` 工具把
//! 这项配置交给 `statusline-setup` 子代理。子代理引导用户写出想显示的内容，
//! 读取现有的状态栏配置，修改或新建配置，并确认配置的命令可以运行。
//!
//! 子代理由模型派发，而不是由命令直接运行：请求里的 `agent` 字段只是对话
//! 实例上的一个标签，不会让模型以子代理的身份运行，也不会带上子代理的
//! 系统提示和工具限制。
//!
//! 用法：
//!
//! - `/statusline`：开始配置状态栏。
//! - `/statusline 显示当前模型和剩余上下文`：直接说明想显示的内容。

use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandOrigin,
    SlashCommandRegistryBackend, SlashCommandResult,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// `/statusline` 在注册表里的名称。
pub const STATUSLINE_COMMAND_NAME: &str = "statusline";

/// 协助完成这项配置的子代理的名称，模型通过 `Agent` 工具按名称派发。
pub const STATUSLINE_SETUP_AGENT: &str = "statusline-setup";

/// 没有给出参数时使用的请求。
const DEFAULT_REQUEST: &str = "我想配置状态栏，请帮我完成。";

/// 随用户的请求一起提交给模型的说明：告诉模型怎样把这项配置交给子代理。
const SETUP_NOTE: &str = "\n\n请使用 Agent 工具完成这项配置，subagent_type 填写 statusline-setup，\
     把上面的要求原样作为任务交给它，由它引导我完成状态栏的配置。不要自己修改配置，\
     也不要加载名称相近的技能或命令。";

/// `/statusline` 命令的处理程序：把用户的请求作为一轮输入提交给模型。
pub struct StatuslineCommand;

impl StatuslineCommand {
    /// 命令在补全列表和可用扩展清单里显示的说明。
    pub fn description() -> &'static str {
        "由用户输入 /statusline 执行：把配置状态栏的请求交给 statusline-setup 子代理，\
         参数是想在状态栏里显示的内容"
    }

    /// 把用户的参数变成提交给模型的输入。
    fn prompt(raw_args: &str) -> String {
        let request = raw_args.trim();
        let request = if request.is_empty() {
            DEFAULT_REQUEST
        } else {
            request
        };
        format!("{request}{SETUP_NOTE}")
    }
}

impl SlashCommandHandler for StatuslineCommand {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(SlashCommandResult::Submit(Self::prompt(raw_args))) })
    }
}

/// 把内置的 `/statusline` 登记到注册表。登记属于注册表自己的代次，随注册表一起
/// 退役。
///
/// # Errors
///
/// 名称不合法，或者已经被别的命令占用时返回错误。
pub fn register(
    registry: &crate::SlashCommandRegistry,
    command: Arc<StatuslineCommand>,
) -> Result<(), SlashCommandError> {
    registry
        .register_as(
            STATUSLINE_COMMAND_NAME,
            StatuslineCommand::description(),
            &[],
            SlashCommandOrigin::Other,
            command,
        )
        .map(|_| ())
}
