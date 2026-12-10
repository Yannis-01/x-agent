//! 斜杠命令注册表的 Cordis 适配器。

use crate::SlashCommandRegistry;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use std::{convert::Infallible, sync::Arc};

/// 斜杠命令插件：创建注册表并把它发布为服务。
pub struct SlashCommandPlugin;

impl Plugin for SlashCommandPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = cordis_plugin_sdk::ResourceError;

    fn name(&self) -> &str {
        skill_command_contracts::SlashCommandRegistryService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), Self::ApplyError> {
        let registry = SlashCommandRegistry::new();
        // 内置的 `/reload`：与 `POST /server/reload` 做同样的事，见 `reload` 模块。
        // 它由注册表自己提供，登记在注册表的代次里，随注册表一起退役。
        if let Err(error) = crate::reload::register(
            &registry,
            Arc::new(crate::reload::ReloadCommand::new(context.context().clone())),
        ) {
            // 全新的注册表里只有这一条登记，失败只可能是名称不合法或被占用。
            tracing::warn!(error = %error, "the built-in /reload command cannot be registered");
        }
        let registry = skill_command_contracts::SlashCommandRegistryService::new(registry);
        context.provide(Arc::new(registry.clone()))?;
        // 撤回服务发布只能让新的调用方找不到服务；已经拿到服务引用的调用方
        // 仍然可以调用，贡献方手里的注册句柄也仍然有效。所以取消时显式退役
        // 注册表：之后它不再受理新的注册和调用，已有的注册全部摘除，并且等
        // 已经开始执行的处理程序结束后才算退役完成。
        let cancellation = context.cancellation();
        context.spawn_task(async move {
            cancellation.cancelled().await;
            registry.retire().await;
        })?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
