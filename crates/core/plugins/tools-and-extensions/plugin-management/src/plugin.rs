//! 插件管理的 Cordis 适配器。

use crate::PluginCatalog;
use crate::catalog::SharedPluginCatalog;
use crate::config::PluginConfig;
use crate::providers::ComponentCatalogs;
use crate::settings::SettingsAccess;
use configuration_and_feature_flags_contracts::services::{
    ConfigChanged, ConfigSchemaRegistry, SettingsChange, SettingsProvider, SettingsWriter,
};
use cordis_plugin_sdk::{
    CallbackError, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use plugin_management_contracts::{PluginError, PluginManagementService};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use std::{convert::Infallible, sync::Arc};
use subagent_management_contracts::SubagentCatalogService;

fn unavailable(error: impl std::fmt::Display) -> PluginError {
    PluginError::Unavailable(error.to_string())
}

/// 插件管理插件：读取安装记录和市场注册表，登记插件携带的组件，并发布
/// `codeagent.plugin.management`。
///
/// 配置模块和三个扩展目录都是可选依赖。配置模块挂载时，启用状态保存在设置
/// 文件里；没有挂载时，已安装的插件全部按启用处理，启用和禁用的请求被拒绝。
pub struct PluginManagementPlugin;

impl Plugin for PluginManagementPlugin {
    type Config = PluginConfig;
    type Input = PluginConfig;
    type PrepareError = Infallible;
    type ApplyError = PluginError;

    fn name(&self) -> &str {
        PluginManagementService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 配置模块和三个扩展目录都是可选依赖：配置模块挂载时启用状态保存在
        // 设置文件里；某个目录挂载时，插件携带的相应组件被登记到它那里。
        InjectSpec::none()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<SettingsWriter>()
            .optional::<SkillCatalogService>()
            .optional::<CommandCatalogService>()
            .optional::<SubagentCatalogService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Config,
    ) -> Result<(), Self::ApplyError> {
        // 配置模块的读写两个服务要么都在，要么都不在。
        let settings = match (
            context.service_snapshot::<SettingsProvider>(),
            context.service_snapshot::<SettingsWriter>(),
        ) {
            (Ok(provider), Ok(writer)) => {
                if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() {
                    SettingsAccess::register(&registry).map_err(unavailable)?;
                }
                Some(SettingsAccess::new(provider, writer))
            }
            _ => None,
        };
        let has_settings = settings.is_some();
        let catalogs = ComponentCatalogs {
            skills: context.service_snapshot::<SkillCatalogService>().ok(),
            commands: context.service_snapshot::<CommandCatalogService>().ok(),
            agents: context.service_snapshot::<SubagentCatalogService>().ok(),
        };
        let catalog = Arc::new(PluginCatalog::new(config.clone(), settings, catalogs));

        // 先按当前的记录登记来源，再发布服务：使用者看到服务时，已启用插件
        // 携带的技能、命令和子代理已经可用。
        catalog.reconcile().await;
        if has_settings {
            // 设置被其他途径改写时（例如客户端直接修改 `enabledPlugins`），
            // 按新的状态重新登记来源。
            let listener_catalog = catalog.clone();
            context
                .on::<ConfigChanged>(
                    Listener::observer(move |_, _change: SettingsChange| {
                        let catalog = listener_catalog.clone();
                        async move {
                            catalog.reconcile().await;
                            Ok::<(), CallbackError>(())
                        }
                    })
                    .options(ListenerOptions::global()),
                )
                .map_err(unavailable)?;
        }
        context
            .provide(Arc::new(PluginManagementService::new(SharedPluginCatalog(
                catalog.clone(),
            ))))
            .map_err(unavailable)?;

        // 退役时注销这个目录登记的全部来源，并让它拒绝之后的操作。服务的句柄
        // 可能仍被调用方持有，因此不能只依靠句柄被丢弃。清理登记在框架的
        // 退役钩子里：后台任务在取消时会被直接丢弃，等不到它执行清理。
        let retiring = catalog.clone();
        context
            .defer_sync("retire plugin management", move || {
                retiring.retire();
                Ok::<(), PluginError>(())
            })
            .map_err(unavailable)?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
