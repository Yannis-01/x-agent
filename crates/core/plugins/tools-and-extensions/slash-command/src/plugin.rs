//! 斜杠命令注册表的 Cordis 适配器。

use crate::SlashCommandRegistry;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::HttpServerService;
use std::{convert::Infallible, io, sync::Arc};

/// 斜杠命令插件：创建注册表并把它发布为服务。
pub struct SlashCommandPlugin;

impl Plugin for SlashCommandPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        skill_command_contracts::SlashCommandRegistryService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        // 技能、命令目录、Turn 接纳端口与对话运行时都在请求时经根上下文解析；
        // 这里只声明激活时登记路由所需的 HTTP 服务。
        InjectSpec::none().optional::<HttpServerService>()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), Self::ApplyError> {
        let registry = SlashCommandRegistry::with_context(context.context().clone());
        // 内置的 `/reload`：与 `POST /server/reload` 做同样的事，见 `reload` 模块。
        // 它由注册表自己提供，登记在注册表的代次里，随注册表一起退役。
        if let Err(error) = crate::reload::register(
            &registry,
            Arc::new(crate::reload::ReloadCommand::new(context.context().clone())),
        ) {
            // 全新的注册表里只有内置命令，失败只可能是名称不合法或被占用。
            agent_telemetry::event!(Warn, "the built-in /reload command cannot be registered");
            tracing::warn!(error = %error, "the built-in /reload command cannot be registered");
        }
        // 内置的 `/statusline`：把用户的请求提交给模型，见 `statusline` 模块。
        if let Err(error) =
            crate::statusline::register(&registry, Arc::new(crate::statusline::StatuslineCommand))
        {
            agent_telemetry::event!(
                Warn,
                "the built-in /statusline command cannot be registered"
            );
            tracing::warn!(error = %error, "the built-in /statusline command cannot be registered");
        }
        let registry = Arc::new(skill_command_contracts::SlashCommandRegistryService::new(
            registry,
        ));
        context
            .provide(Arc::clone(&registry))
            .map_err(io::Error::other)?;
        // 斜杠命令的 HTTP 边界随本代次登记；HTTP 服务缺席时不登记，登记失败则
        // 阻止激活，避免出现“注册表已发布但接口缺失”的半就绪状态。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context).map_err(io::Error::other)?;
            crate::http::register(
                &context,
                &registrar,
                Arc::clone(&registry),
                context.context().clone().root(),
            )
            .map_err(io::Error::other)?;
        }
        // 撤回服务发布只能让新的调用方找不到服务；已经拿到服务引用的调用方
        // 仍然可以调用，贡献方手里的注册句柄也仍然有效。所以取消时显式退役
        // 注册表：之后它不再受理新的注册和调用，已有的注册全部摘除，并且等
        // 已经开始执行的处理程序结束后才算退役完成。
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                registry.retire().await;
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

mod factory;
mod turn_submission;
pub use factory::{Activation, Factory};
pub use turn_submission::TurnSubmissionPublisher;
