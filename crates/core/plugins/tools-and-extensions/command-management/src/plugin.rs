//! 文件型命令目录的 Cordis 适配器。

use crate::{CommandCatalog, CommandConfig};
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
use skill_command_contracts::ExtensionError;
use skill_command_contracts::lookup_hook_service;
use std::{convert::Infallible, sync::Arc, time::Duration};

/// 斜杠命令同步器重新读取目录的间隔。
const SLASH_SYNC_INTERVAL: Duration = Duration::from_secs(1);

/// 命令管理插件：创建命令目录并发布服务，再把命令同步到斜杠命令注册表。
pub struct CommandPlugin;

impl Plugin for CommandPlugin {
    type Config = CommandConfig;
    type Input = CommandConfig;
    type PrepareError = Infallible;
    type ApplyError = ExtensionError;

    fn name(&self) -> &str {
        skill_command_contracts::CommandCatalogService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 可选：注册表挂载时贡献 `/<commandname>`；HTTP 服务挂载时登记命令接口。
        InjectSpec::none()
            .optional::<HttpServerService>()
            .optional::<skill_command_contracts::SlashCommandRegistryService>()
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
        let catalogue = Arc::new(CommandCatalog::load_with_compat(
            config,
            compat_flags.clone(),
        )?);
        // 文件头里的钩子在命令被加载时登记。钩子插件晚于本插件挂载，所以这里
        // 只留下查找钩子服务的方式，登记时再查找。
        catalogue
            .frontmatter_hooks()
            .set_hook_lookup(lookup_hook_service(&context.context().clone()));
        let catalog = Arc::new(skill_command_contracts::CommandCatalogService::from_shared(
            catalogue.clone(),
        ));
        context
            .provide(catalog.clone())
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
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
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
        }
        // 命令的 HTTP 边界随本代次登记：目录与路由由同一个插件拥有，
        // 登记失败即激活失败。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http
                .registrar_for(&context)
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
            crate::http::register(&context, &registrar, catalog.clone())
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
        }
        // 先为“退役目录”的任务留一份服务句柄：下面的同步任务会取得 `catalog`
        // 的所有权，之后就不能再从这里复制了。
        let retiring = catalog.clone();
        // 退役目录：撤销它删除文件的资格。目录的句柄可能仍被调用方持有，而
        // 新一代的目录正在使用同一个目录下的资产，旧句柄如果还能删除文件，
        // 就会把新一代正在使用的资产删掉。这一步不依赖斜杠注册表是否存在。
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                retiring.retire();
            })
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;

        let mut slash = None;
        if let Ok(registry) =
            context.service_snapshot::<skill_command_contracts::SlashCommandRegistryService>()
        {
            let sync = Arc::new(
                crate::slash::CommandSlashSync::new()
                    .with_inline(Arc::new(inline_shell(&context)))
                    .with_subtasks(Arc::new(skill_command_contracts::BackgroundSubtasks::new(
                        context.context().clone(),
                    ))),
            );
            // 目录扫描在阻塞线程池上完成，不占 Tokio 的执行线程。
            if let Some(commands) = crate::slash::CommandSlashSync::snapshot(catalog.clone()).await
            {
                sync.sync(&registry, &catalog, commands);
            }
            let polling_registry = Arc::clone(&registry);
            let polling_sync = Arc::clone(&sync);
            let polling_catalog = catalog.clone();
            let cancellation = context.cancellation();
            context
                .spawn_task(async move {
                    loop {
                        tokio::select! {
                            biased;
                            () = cancellation.cancelled() => break,
                            _ = tokio::time::sleep(SLASH_SYNC_INTERVAL) => {
                                if let Some(commands) =
                                    crate::slash::CommandSlashSync::snapshot(polling_catalog.clone())
                                        .await
                                {
                                    polling_sync.sync(&polling_registry, &polling_catalog, commands);
                                }
                            }
                        }
                    }
                })
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
            slash = Some((registry, sync));
        }
        // 命令定义的钩子：启动后收集一次，配置变化后重新收集。重载命令时的
        // 收集在 `reload` 模块里，与斜杠命令的对齐放在同一次重载中。
        let hooks = Arc::new(crate::hook_definitions::HookSource::new(
            &context,
            Arc::clone(&catalogue),
        ));
        crate::hook_definitions::mount(&context, Arc::clone(&hooks))?;
        // `server.reload`：让斜杠命令立即与目录对齐，并报告重新扫描的结果，
        // 见 `reload` 模块。
        crate::reload::mount(
            &context,
            crate::reload::ReloadSources {
                catalog: catalog.clone(),
                slash,
                hooks,
            },
        )?;
        Ok(())
    }
}

fn register_compatibility_fields(registry: &ConfigSchemaRegistry) {
    if registry
        .register_fields(compatibility_field_registration())
        .is_err()
    {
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
        Err(_) => tracing::warn!("compatibility asset settings could not be read"),
    }
}

/// 执行正文里的内联命令的组件。命令执行服务可能晚于本插件挂载，所以只在
/// 这里留下查找它的方式，执行时再查找。
fn inline_shell(context: &PluginRunContext) -> skill_command_contracts::InlineShell {
    skill_command_contracts::InlineShell::new(skill_command_contracts::lookup_shell_service(
        &context.context().clone(),
    ))
}

mod factory;
pub use factory::{Activation, Factory};

#[cfg(test)]
#[path = "../tests/unit/plugin/tests.rs"]
mod tests;
