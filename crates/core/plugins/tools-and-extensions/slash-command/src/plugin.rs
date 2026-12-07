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
        let registry =
            skill_command_contracts::SlashCommandRegistryService::new(SlashCommandRegistry::new());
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
