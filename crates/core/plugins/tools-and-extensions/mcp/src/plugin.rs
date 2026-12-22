//! MCP 客户端的 Cordis 适配器。
//!
//! 插件激活时启动登记表并发布 `codeagent.mcp`。登记表作为插件代次里的任务
//! 运行：插件退役时任务被取消，它持有的连接和工具登记随之回收。

use crate::store::{LocalConfigStore, ProviderSettings};
use crate::{McpConfig, registry};
use codeagent_plugin_tool_runtime::ToolSessionDiscoveryService;
use configuration_and_feature_flags_contracts::services::{
    ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service, ServiceLookupError};
use core_runtime_services::event_scopes::EventScopesService;
use core_runtime_services::http_server::HttpServerService;
use core_runtime_services::public_events::PublicEventMappingService;
use mcp_contracts::{McpService, McpToolHookExecutorService};
use std::{
    convert::Infallible,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use tool_execution_contracts::ToolRuntimeService;

/// MCP 客户端的 Cordis 组件：激活时启动登记表并发布 `codeagent.mcp`。
pub struct McpPlugin;

impl Plugin for McpPlugin {
    type Config = McpConfig;
    type Input = McpConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        McpService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<ToolSessionDiscoveryService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<SettingsWriter>()
            .optional::<HttpServerService>()
            .optional::<PublicEventMappingService>()
            .optional::<EventScopesService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let settings = settings(&context, &config.directory, config.global_store.clone())?;
        // 早期版本把项目本地的服务器写在设置文件里，启动时把它们迁到全局状态文件。
        // 迁移失败只记录日志：旧条目留在原处，不再生效。
        if let Some(settings) = &settings {
            match settings.migrate_local_servers().await {
                Ok(0) => (),
                Ok(count) => {
                    agent_telemetry::event!(
                        Info,
                        "local MCP servers were moved into the global store",
                    );
                    tracing::info!(count, "local MCP servers were moved into the global store");
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "earlier local MCP servers could not be moved");
                    tracing::warn!(
                        %error,
                        "earlier local MCP servers could not be moved"
                    )
                }
            }
        }
        // 传输适配器在场时登记 MCP 对外事件；适配器缺席不影响 MCP 服务本身。
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            public_events::register(&context, &registry)?;
        }
        // 工具运行时是硬依赖，`require` 保证这里一定能取得。
        let runtime = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(io::Error::other)?;
        let discovery = context
            .service_snapshot::<ToolSessionDiscoveryService>()
            .map_err(io::Error::other)?;
        let mut store = LocalConfigStore::new(config.directory.as_ref(), settings);
        store.locked_servers = config.locked_servers.clone();
        store
            .managed_mcp_file
            .clone_from(&config.startup.managed_mcp_file);
        let environment = &crate::env_access::ENVIRONMENT;
        let primary = config.asset_data_dir.clone().unwrap_or_else(|| {
            environment
                .var_os("CODEAGENT3_CONFIG_DIR")
                .filter(|path| !path.is_empty())
                .map(std::path::PathBuf::from)
                .map(|path| codeagent_extension_assets::expand_tilde(&path))
                .unwrap_or_else(|| crate::store::home_dir().join(".cac"))
        });
        store.additional_mcp_file = environment
            .var_os("CODEAGENT3_ADDITIONAL_ASSETS_DIR")
            .map(std::path::PathBuf::from)
            .and_then(|path| {
                codeagent_extension_assets::distinct_additional_assets_dir(&path, &primary)
            })
            .map(|path| path.join(".mcp.json"));
        store.strict = config.startup.strict
            || environment
                .var_os("CODEAGENT3_STRICT_MCP_CONFIG")
                .is_some_and(|value| value == "true");
        store.startup_dynamic = match &config.startup.dynamic {
            Some(servers) => Some(Ok(servers.clone())),
            None => environment
                .var_os("CODEAGENT3_DYNAMIC_MCP_CONFIG")
                .filter(|value| !value.is_empty())
                .map(|value| {
                    value
                        .to_str()
                        // Inline environment JSON has no config file origin.
                        .and_then(|text| crate::config::parse_launch_document(text, None).ok())
                        .ok_or_else(|| "invalid dynamic MCP configuration".to_owned())
                }),
        };
        if let Some(raw) = crate::env_access::ENVIRONMENT.var_os("CODEAGENT3_LOCKED_MCP_SERVERS") {
            let raw = raw
                .into_string()
                .map_err(|_| io::Error::other("invalid MCP server list encoding"))?;
            let names = serde_json::from_str::<Vec<String>>(&raw)
                .unwrap_or_else(|_| raw.split(',').map(|name| name.trim().to_owned()).collect());
            store
                .locked_servers
                .extend(names.into_iter().filter(|name| !name.is_empty()));
        }
        let store = Arc::new(store);
        let (registry, run) = registry::launch(registry::RegistryOptions {
            receipts: config.receipts.clone(),
            store,
            runtime,
            discovery,
            scope: config.tool_scope.clone(),
            directory: Arc::clone(&config.directory),
            launcher: Arc::clone(&config.launcher),
            // 事件上下文在激活之后仍然可以用来发起事件和 waterfall。
            hooks: context.context().clone(),
        });
        let service = registry.service();
        let http_service = service.clone();
        let agent_service = service.clone();
        if let Err(error) = context.spawn_task(run) {
            // 框架不会显示插件返回的错误，这里先记录下来再返回。
            agent_telemetry::event!(Error, "the MCP registry task cannot be started");
            tracing::error!(?error, "the MCP registry task cannot be started");
            return Err(io::Error::other("the MCP registry task cannot be started"));
        }
        context.provide(Arc::new(service)).map_err(|error| {
            agent_telemetry::event!(Error, "the MCP service cannot be published");
            tracing::error!(%error, "the MCP service cannot be published");
            io::Error::other("the MCP service cannot be published")
        })?;
        // 代理定义里内联声明的 MCP 服务器：代理开始时登记，关闭时移除，见
        // `agent_servers` 模块。
        crate::agent_servers::mount(&context, agent_service)?;
        // 路由随当前代次登记；HTTP 服务缺席时只发布服务，登记失败则阻止激活。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context).map_err(io::Error::other)?;
            crate::http::register(&context, &registrar, http_service).map_err(io::Error::other)?;
        }
        // `server.reload`：重新读取配置，让作用域内的连接与之一致，见 `reload`
        // 模块。
        crate::reload::mount(&context, Arc::clone(&registry))?;
        // 会话切换工作目录后，项目级的配置改从新的目录读取，见 `cwd` 模块。
        crate::cwd::mount(&context, Arc::clone(&registry))?;
        // mcp_tool 型 Hook 通过这个服务在已有的连接上调用工具。
        context
            .provide(Arc::new(McpToolHookExecutorService(
                registry.hook_executor(),
            )))
            .map(|_| ())
            .map_err(|error| {
                agent_telemetry::event!(Error, "the MCP hook executor cannot be published");
                tracing::error!(
                    %error,
                    "the MCP hook executor cannot be published"
                );
                io::Error::other("the MCP hook executor cannot be published")
            })
    }
}

/// 配置插件的三个服务要么同时可用，要么同时缺席。可用时登记 MCP 的字段并返回
/// 读写入口；缺席时 MCP 只读取项目文件和运行时登记。
fn settings(
    context: &PluginRunContext,
    directory: &Path,
    global_store: Option<PathBuf>,
) -> io::Result<Option<ProviderSettings>> {
    let missing = |error: &ServiceLookupError| matches!(error, ServiceLookupError::Missing { .. });
    let registry = context.service_snapshot::<ConfigSchemaRegistry>();
    let provider = context.service_snapshot::<SettingsProvider>();
    let writer = context.service_snapshot::<SettingsWriter>();
    match (registry, provider, writer) {
        (Ok(registry), Ok(provider), Ok(writer)) => {
            ProviderSettings::register(&registry).map_err(|error| {
                agent_telemetry::event!(Error, "the MCP settings fields cannot be registered");
                tracing::error!(%error, "the MCP settings fields cannot be registered");
                io::Error::other("the MCP settings fields cannot be registered")
            })?;
            Ok(Some(ProviderSettings::new(
                (*provider).clone(),
                (*writer).clone(),
                directory,
                global_store,
            )))
        }
        (Err(error), _, _) if missing(&error) => Ok(None),
        (_, Err(error), _) if missing(&error) => Ok(None),
        (_, _, Err(error)) if missing(&error) => Ok(None),
        _ => Err(io::Error::other(
            "the settings registry, provider and writer must be available together",
        )),
    }
}

mod factory;
mod public_events;
pub use factory::{Activation, Factory};
