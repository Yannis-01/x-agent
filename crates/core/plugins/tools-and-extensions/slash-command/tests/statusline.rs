//! 内置命令 `/statusline`：它由插件登记，调用时把用户的请求作为一轮输入提交给模型。

use codeagent_plugin_slash_command::{
    STATUSLINE_COMMAND_NAME, SlashCommandPlugin, StatuslineCommand,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandHandler, SlashCommandOrigin, SlashCommandRegistryService,
    SlashCommandResult,
};
use std::path::Path;
use std::sync::Arc;

/// 挂载斜杠命令插件并取得它发布的注册表。
async fn mount() -> (Runtime, Arc<SlashCommandRegistryService>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    context
        .spawn(PreparedPlugin::prepare(SlashCommandPlugin, ()).unwrap())
        .await
        .unwrap();
    let registry = context
        .reflect()
        .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    (runtime, registry)
}

/// 一次由会话发起的调用。
fn invocation(session_id: &'static str) -> SlashCommandContext<'static> {
    SlashCommandContext {
        session_id: Some(session_id),
        directory: Some(Path::new(".")),
        cancellation: Default::default(),
    }
}

/// 直接调用处理程序，返回它提交给模型的输入。
async fn prompt_of(raw_args: &str) -> String {
    let context = invocation("session");
    match StatuslineCommand.execute(raw_args, &context).await.unwrap() {
        SlashCommandResult::Submit(prompt) => prompt,
        SlashCommandResult::Text(text) => panic!("/statusline submits to the model, got {text:?}"),
    }
}

#[tokio::test]
async fn the_plugin_registers_the_builtin_command() {
    let (_runtime, registry) = mount().await;
    let builtin = registry
        .list()
        .into_iter()
        .find(|command| command.name == STATUSLINE_COMMAND_NAME)
        .expect("/statusline is registered by the plugin");
    assert_eq!(builtin.description, StatuslineCommand::description());
    assert!(builtin.aliases.is_empty());
    assert_eq!(builtin.origin, SlashCommandOrigin::Other);
}

#[tokio::test]
async fn the_command_submits_the_users_request_to_the_model() {
    let (_runtime, registry) = mount().await;
    let result = registry
        .dispatch(
            STATUSLINE_COMMAND_NAME,
            "显示当前模型和剩余上下文",
            &invocation("session"),
        )
        .await
        .unwrap();
    let SlashCommandResult::Submit(prompt) = result else {
        panic!("/statusline submits to the model, got {result:?}");
    };
    // 用户的请求在最前面，模型把它读作用户想要的内容。
    assert!(prompt.starts_with("显示当前模型和剩余上下文"), "{prompt}");
}

#[tokio::test]
async fn without_arguments_the_command_still_starts_the_setup() {
    let prompt = prompt_of("   ").await;
    assert!(!prompt.trim().is_empty());
    assert!(prompt.contains("statusline-setup"), "{prompt}");
}

#[tokio::test]
async fn the_prompt_names_the_subagent_that_handles_the_setup() {
    let prompt = prompt_of("显示当前模型").await;
    assert!(prompt.contains("statusline-setup"), "{prompt}");
    assert!(prompt.contains("状态栏"), "{prompt}");
}
