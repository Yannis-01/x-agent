//! 命令定义的钩子：把现有的命令清单交给钩子，再把钩子返回的清单应用到目录。
//!
//! 收集在三个时机进行：插件启动后、重载命令时（见 `reload` 模块）、配置变化后
//! （钩子的脚本写在配置里）。
//!
//! 目录的读取是同步的，放在阻塞线程池上；钩子本身是异步的。所以收集不能放在
//! 目录读取命令的过程中，只能在后台事先完成，再由目录在列出和查找时应用。斜杠
//! 命令注册表每一秒同步一次，修改最迟在一秒之后到达注册表。
//!
//! 没有监听方时钩子原样返回交给它的清单，目录不做任何修改。钩子失败时保留
//! 上一次的修改，并记一条警告。

use configuration_and_feature_flags_contracts::services::{ConfigChanged, SettingsChange};
use cordis_plugin_sdk::{
    CallbackError, Context, Event, Listener, ListenerOptions, PluginRunContext,
};
use skill_command_contracts::{CommandDefinitionsArgs, CommandDefinitionsHook, ExtensionError};
use std::sync::Arc;

use crate::CommandCatalog;

/// 收集钩子的修改需要的句柄。
pub(crate) struct HookSource {
    /// 具体的目录：读取现有清单，应用修改。
    catalog: Arc<CommandCatalog>,
    /// 发起事件用的上下文。插件的上下文在激活结束后不能再用，所以在激活时
    /// 保存这一份。
    context: Context,
}

impl HookSource {
    /// 在插件激活时创建。
    pub(crate) fn new(context: &PluginRunContext, catalog: Arc<CommandCatalog>) -> Self {
        Self {
            catalog,
            context: context.context().clone(),
        }
    }
}

/// 收集一次：把现有的命令清单交给钩子，把返回的清单应用到目录。
pub(crate) async fn collect(source: &HookSource) {
    let catalog = Arc::clone(&source.catalog);
    let current = match tokio::task::spawn_blocking(move || catalog.current_commands()).await {
        Ok(Ok(commands)) => commands,
        Ok(Err(error)) => {
            agent_telemetry::event!(Warn, "command_hook_input_unavailable");
            tracing::warn!(error = %error, "command_hook_input_unavailable");
            return;
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "command_hook_input_task_failed");
            tracing::warn!(error = %error, "command_hook_input_task_failed");
            return;
        }
    };
    let args = CommandDefinitionsArgs {
        // 启动、重载和配置变化都不属于某个会话。
        session_id: None,
        cwd: std::env::current_dir().unwrap_or_default(),
        commands: current.clone(),
    };
    let untouched = current;
    let returned = match source
        .context
        .waterfall::<CommandDefinitionsHook, _, _>(args, move |_| {
            let untouched = untouched.clone();
            async move { Ok::<_, CallbackError>(untouched) }
        })
        .await
    {
        Ok(returned) => returned,
        Err(error) => {
            // 钩子失败时保留上一次的修改，与重构前的实现一致。
            agent_telemetry::event!(Warn, "command_definitions_hook_failed");
            tracing::warn!(
                event = CommandDefinitionsHook::NAME,
                error = ?error,
                "command_definitions_hook_failed"
            );
            return;
        }
    };
    let catalog = Arc::clone(&source.catalog);
    let applied =
        tokio::task::spawn_blocking(move || catalog.apply_hook_definitions(&returned)).await;
    match applied {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            agent_telemetry::event!(Warn, "command_hook_edits_not_applied");
            tracing::warn!(error = %error, "command_hook_edits_not_applied");
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "command_hook_edits_task_failed");
            tracing::warn!(error = %error, "command_hook_edits_task_failed");
        }
    }
}

/// 启动后收集一次，并在配置变化后重新收集。重载命令时的收集在 `reload` 模块里。
pub(crate) fn mount(
    context: &PluginRunContext,
    source: Arc<HookSource>,
) -> Result<(), ExtensionError> {
    let initial = Arc::clone(&source);
    context
        .spawn_task(async move {
            collect(&initial).await;
        })
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    context
        .on::<ConfigChanged>(
            Listener::observer(move |_, _change: SettingsChange| {
                let source = Arc::clone(&source);
                async move {
                    collect(&source).await;
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    Ok(())
}
