//! 插件管理的 Cordis 适配器。

use crate::PluginCatalog;
use crate::catalog::SharedPluginCatalog;
use crate::config::PluginConfig;
use crate::providers::{ComponentCatalogs, ExtensionHandle};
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
use std::time::{Duration, Instant};
use std::{convert::Infallible, sync::Arc};
use subagent_management_contracts::SubagentCatalogService;

fn unavailable(error: impl std::fmt::Display) -> PluginError {
    PluginError::Unavailable(error.to_string())
}

/// 插件扩展开关：默认启用，取值 `0` / `false` / `off` / `no` 时关闭。
const EXTENSIONS_ENV: &str = "CODEAGENT_PLUGIN_EXTENSIONS";
/// 服务发现轮询间隔。
const DISCOVERY_INTERVAL: Duration = Duration::from_millis(250);
/// 发现扩展服务的最长等待时间（毫秒），可用环境变量覆盖以便测试。
const DISCOVERY_TIMEOUT_ENV: &str = "CODEAGENT_PLUGIN_EXTENSIONS_DISCOVERY_TIMEOUT_MS";
const DEFAULT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);

/// 插件扩展开关是否启用。
fn plugin_extensions_enabled() -> bool {
    !std::env::var_os(EXTENSIONS_ENV).is_some_and(|value| {
        matches!(
            value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// 发现超时：默认 60 秒，可用环境变量覆盖（测试用短超时）。
fn discovery_timeout() -> Duration {
    std::env::var(DISCOVERY_TIMEOUT_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_DISCOVERY_TIMEOUT)
}

/// 启动可取消的服务发现轮询：扩展 sidecar 晚于插件管理挂载，`apply` 时服务
/// 还不存在。发现服务后只对齐插件扩展，不重复登记其他组件。
fn spawn_extension_discovery(
    context: &PluginRunContext,
    catalog: Arc<PluginCatalog>,
    handle: ExtensionHandle,
) {
    let context = context.clone();
    let cancellation = context.cancellation();
    let timeout = discovery_timeout();
    tokio::spawn(async move {
        let started = Instant::now();
        loop {
            if cancellation.is_cancelled() {
                return;
            }
            if let Ok(service) =
                context.service_snapshot::<plugin_management_contracts::PluginExtensionService>()
            {
                *handle.write().await = Some(service);
                if let Some(report) = catalog.reconcile_extensions_from_cache().await {
                    tracing::info!(
                        target: "codeagent_extension_sidecar",
                        registered = report.registered,
                        removed = report.removed,
                        skipped = report.skipped,
                        failures = report.failures.len(),
                        "plugin extensions reconciled after the sidecar mounted"
                    );
                }
                return;
            }
            if started.elapsed() >= timeout {
                tracing::warn!(
                    target: "codeagent_extension_sidecar",
                    timeout_ms = timeout.as_millis() as u64,
                    enabled_plugins = catalog.enabled_plugin_count(),
                    "plugin extension service was not published; plugin extensions stay disabled until the next settings change or reload"
                );
                return;
            }
            tokio::select! {
                _ = cancellation.cancelled() => return,
                _ = tokio::time::sleep(DISCOVERY_INTERVAL) => {}
            }
        }
    });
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
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<SettingsWriter>()
            .optional::<SkillCatalogService>()
            .optional::<CommandCatalogService>()
            .optional::<SubagentCatalogService>()
            .optional::<McpService>()
            .optional::<HttpServerService>()
            // 扩展服务晚于本插件挂载：先声明依赖，服务发现轮询才能看到它。
            .optional::<plugin_management_contracts::PluginExtensionService>()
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
        let extension_handle = catalogs.extension_handle();
        let mut catalog = PluginCatalog::new(config.clone(), settings, catalogs);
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
        if plugin_extensions_enabled() {
            spawn_extension_discovery(&context, Arc::clone(&catalog), extension_handle);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_timeout_reads_the_environment() {
        // 环境变量是进程级的，两个断言放在同一个用例里。
        unsafe { std::env::set_var(DISCOVERY_TIMEOUT_ENV, "250") };
        assert_eq!(discovery_timeout(), Duration::from_millis(250));
        unsafe { std::env::set_var(DISCOVERY_TIMEOUT_ENV, "not-a-number") };
        assert_eq!(discovery_timeout(), DEFAULT_DISCOVERY_TIMEOUT);
        unsafe { std::env::remove_var(DISCOVERY_TIMEOUT_ENV) };
        assert_eq!(discovery_timeout(), DEFAULT_DISCOVERY_TIMEOUT);
    }
}
