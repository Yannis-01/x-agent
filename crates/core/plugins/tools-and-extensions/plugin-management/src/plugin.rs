//! 插件管理的 Cordis 适配器。

use crate::PluginCatalog;
use crate::catalog::SharedPluginCatalog;
use crate::config::PluginConfig;
use crate::providers::ComponentCatalogs;
use crate::settings::SettingsAccess;
use configuration_and_feature_flags_contracts::services::{
    ChangeTarget, ConfigChanged, ConfigSchemaRegistry, SettingsChange, SettingsProvider,
    SettingsWriter,
};
use cordis_plugin_sdk::{
    CallbackError, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use core_runtime_services::http_server::HttpServerService;
use mcp_contracts::McpService;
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
/// 配置模块、三个扩展目录和 MCP 客户端都是可选依赖。配置模块挂载时，启用状态
/// 保存在设置文件里；没有挂载时，已安装的插件全部按启用处理，启用和禁用的请求
/// 被拒绝。某个目录或 MCP 客户端挂载时，插件携带的相应组件被登记到它那里。
///
/// MCP 客户端必须先于本插件挂载：本插件在激活时取得它的句柄。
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
        // 配置模块、三个扩展目录和 MCP 客户端都是可选依赖：配置模块挂载时启用
        // 状态保存在设置文件里；某个目录或 MCP 客户端挂载时，插件携带的相应组件
        // 被登记到它那里。
        InjectSpec::none()
            .optional::<hook_management_contracts::services::CodeAgentHooksService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<SettingsWriter>()
            .optional::<SkillCatalogService>()
            .optional::<CommandCatalogService>()
            .optional::<SubagentCatalogService>()
            .optional::<McpService>()
            .optional::<HttpServerService>()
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
            mcp: context.service_snapshot::<McpService>().ok(),
            extensions: Default::default(),
        };
        let mut catalog = PluginCatalog::new(config.clone(), settings, catalogs);
        catalog.hook_service = context
            .service_snapshot::<hook_management_contracts::services::CodeAgentHooksService>()
            .ok();
        if let Some(raw) = crate::env_access::ENVIRONMENT.var_os("CODEAGENT3_PLUGIN_DIRS") {
            let raw = raw
                .to_str()
                .ok_or_else(|| unavailable("invalid plugin directory list encoding"))?;
            catalog.inline_dirs = serde_json::from_str(raw).map_err(unavailable)?;
        }
        let catalog = Arc::new(catalog);

        // 先按当前的记录登记来源，再发布服务：使用者看到服务时，已启用插件
        // 携带的技能、命令、子代理和 MCP 服务器已经登记。
        catalog.reconcile().await;
        if has_settings {
            // 设置被其他途径改写时（例如客户端直接修改 `enabledPlugins`），
            // 按新的状态重新登记来源。只关心设置文件的变化：`~/.cac.json` 里没有
            // 插件管理的字段，它的变化（例如技能的使用记录）与启用状态无关。
            let listener_catalog = catalog.clone();
            context
                .on::<ConfigChanged>(
                    Listener::observer(move |_, change: SettingsChange| {
                        let catalog = listener_catalog.clone();
                        async move {
                            if !matches!(change.target, ChangeTarget::GlobalStore) {
                                catalog.reconcile().await;
                            }
                            Ok::<(), CallbackError>(())
                        }
                    })
                    .options(ListenerOptions::global()),
                )
                .map_err(unavailable)?;
        }
        let service = Arc::new(PluginManagementService::new(SharedPluginCatalog(
            catalog.clone(),
        )));
        context.provide(service.clone()).map_err(unavailable)?;
        // 路由随当前代次登记；HTTP 服务缺席时只发布服务，登记失败则阻止激活。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context).map_err(unavailable)?;
            crate::http::register(&context, &registrar, service.as_ref().clone())
                .map_err(unavailable)?;
        }
        // `server.reload`：重新读取安装记录，重新登记已启用插件携带的组件，
        // 并报告结果，见 `reload` 模块。
        crate::reload::mount(&context, Arc::clone(&catalog))?;

        // 退役时移除登记的 MCP 服务器、注销这个目录登记的全部来源，并让它拒绝
        // 之后的操作。服务的句柄可能仍被调用方持有，因此不能只依靠句柄被丢弃。
        // 清理登记在框架的退役钩子里：后台任务在取消时会被直接丢弃，等不到它
        // 执行清理。宿主让 MCP 客户端在本插件之后退役，移除服务器时它还在。
        let retiring = catalog.clone();
        context
            .defer("retire plugin management", move || {
                let retiring = retiring.clone();
                async move {
                    retiring.retire().await;
                    Ok::<(), PluginError>(())
                }
            })
            .map_err(unavailable)?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
