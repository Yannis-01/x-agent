//! 文件型子代理定义目录的 Cordis 适配器。

use crate::{AgentCatalog, SubagentConfig};
use configuration_and_feature_flags_contracts::services::{
    ConfigChanged, ConfigSchemaRegistry, SettingsChange, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, FieldSpec, Registration, WorkspaceBinding, WritableSource,
};
use cordis_plugin_sdk::{
    CallbackError, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use core_runtime_services::http_server::HttpServerService;
use std::{convert::Infallible, sync::Arc};
use subagent_management_contracts::{AgentCatalogError, SubagentCatalogService};

pub struct SubagentManagementPlugin;

impl Plugin for SubagentManagementPlugin {
    type Config = SubagentConfig;
    type Input = SubagentConfig;
    type PrepareError = Infallible;
    type ApplyError = AgentCatalogError;

    fn name(&self) -> &str {
        SubagentCatalogService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 定义目录本身不依赖其他服务。HTTP 服务是可选依赖：存在时登记本
        // 插件的定义管理路由，缺席时只发布目录服务。读取定义的一方
        // （agent 循环侧）查找这里发布的服务，依赖方向是单向的。
        InjectSpec::none()
            .optional::<HttpServerService>()
            // `/context` 的 agent 明细由本域回填：只读目录与计量服务。
            .optional::<context_management_contracts::context::service::ContextTokenMeterService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() {
            register_compatibility_fields(&registry);
        }
        let compat_flags = Arc::new(codeagent_extension_assets::CompatFlags::default());
        let settings = context
            .service_snapshot::<SettingsProvider>()
            .ok()
            .map(|provider| (*provider).clone());
        if let Some(provider) = &settings {
            refresh_compat(provider, &compat_flags).await;
        }
        let catalog = Arc::new(SubagentCatalogService::new(AgentCatalog::load_with_compat(
            config,
            compat_flags.clone(),
        )));
        context
            .provide(catalog.clone())
            .map(|_| ())
            .map_err(|error| AgentCatalogError::Unavailable(error.to_string()))?;
        if let Some(provider) = settings {
            context
                .on::<ConfigChanged>(
                    Listener::observer(move |_, _change: SettingsChange| {
                        let provider = provider.clone();
                        let compat_flags = compat_flags.clone();
                        async move {
                            refresh_compat(&provider, &compat_flags).await;
                            Ok::<(), CallbackError>(())
                        }
                    })
                    .options(ListenerOptions::global()),
                )
                .map_err(|error| AgentCatalogError::Unavailable(error.to_string()))?;
        }
        // 路由随本代次登记；登记失败时激活失败，不留下只有部分接口的代次。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http
                .registrar_for(&context)
                .map_err(|error| AgentCatalogError::Unavailable(error.to_string()))?;
            crate::http::register(&context, &registrar, context.context().clone())?;
        }
        // `server.reload`：重新扫描定义目录并报告结果，见 `reload` 模块。
        crate::reload::mount(&context, Arc::clone(&catalog))?;
        // `/context` 的 agent 明细：订阅分析的 waterfall，用本域目录补齐 agents。
        crate::analyze_details::mount(&context, &catalog)
            .map_err(|error| AgentCatalogError::Unavailable(error.to_string()))?;
        Ok(())
    }
}

fn register_compatibility_fields(registry: &ConfigSchemaRegistry) {
    if registry
        .register_fields(compatibility_field_registration())
        .is_err()
    {
        agent_telemetry::event!(Warn, "compatibility asset settings could not be registered");
        tracing::warn!("compatibility asset settings could not be registered");
    }
}

fn compatibility_field_registration() -> Registration {
    Registration::new(
        "compatibility_assets",
        [
            FieldSpec::boolean("opencodeCompat").only_in([WritableSource::User]),
            FieldSpec::boolean("claudeCompat").only_in([WritableSource::User]),
            FieldSpec::boolean("agentsCompat").only_in([WritableSource::User]),
        ],
    )
}

async fn refresh_compat(
    provider: &SettingsProvider,
    flags: &Arc<codeagent_extension_assets::CompatFlags>,
) {
    let directory = std::env::current_dir().unwrap_or_default();
    let result = async {
        let workspace = provider
            .bind_workspace(WorkspaceBinding {
                root: directory.clone(),
                directory,
                enabled_sources: None,
                flag_document: None,
            })
            .await
            .map_err(|error| error.to_string())?;
        let read = provider
            .read_config(&workspace, None)
            .await
            .map_err(|error| error.to_string())?;
        let ConfigRead::Workspace(view) = read else {
            return Ok::<serde_json::Value, String>(serde_json::json!({}));
        };
        serde_json::to_value(&view.effective).map_err(|error| error.to_string())
    }
    .await;
    match result {
        Ok(effective) => flags.apply(&effective),
        Err(_) => {
            agent_telemetry::event!(Warn, "compatibility asset settings could not be read");
            tracing::warn!("compatibility asset settings could not be read")
        }
    }
}

mod factory;
pub use factory::{Activation, Factory};

#[cfg(test)]
#[path = "../tests/unit/plugin/tests.rs"]
mod tests;
