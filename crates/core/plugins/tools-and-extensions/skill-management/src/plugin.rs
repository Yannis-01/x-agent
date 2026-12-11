//! 文件型技能目录的 Cordis 适配器。

use crate::{SkillCatalog, SkillConfig};
use configuration_and_feature_flags_contracts::services::{ConfigChanged, SettingsChange};
use cordis_plugin_sdk::{
    CallbackError, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use skill_command_contracts::ExtensionError;
use std::{convert::Infallible, sync::Arc, time::Duration};

/// 斜杠命令同步器重新读取目录的间隔。
const SLASH_SYNC_INTERVAL: Duration = Duration::from_secs(1);

/// 技能管理插件：创建技能目录并发布服务，再把技能同步到斜杠命令注册表。
pub struct SkillPlugin;

impl Plugin for SkillPlugin {
    type Config = SkillConfig;
    type Input = SkillConfig;
    type PrepareError = Infallible;
    type ApplyError = ExtensionError;

    fn name(&self) -> &str {
        skill_command_contracts::SkillCatalogService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 斜杠命令注册表和配置模块都是可选依赖：注册表挂载时本插件贡献
        // `/<skillname>` 命令；配置模块挂载时从中读取技能的配置项。未挂载时
        // 目录仍然正常工作，不会被阻塞。
        InjectSpec::none()
            .optional::<skill_command_contracts::SlashCommandRegistryService>()
            .optional::<configuration_and_feature_flags_contracts::services::ConfigSchemaRegistry>()
            .optional::<configuration_and_feature_flags_contracts::services::SettingsProvider>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let catalog = Arc::new(skill_command_contracts::SkillCatalogService::new(
            SkillCatalog::load(config)?,
        ));

        // 配置模块挂载时，登记技能模块使用的配置项并读取它们：可见性覆盖、
        // 额外的技能目录、始终常驻的名单和技能搜索的开关。配置变化后重新读取。
        let settings = self.apply_settings(&context, &catalog).await;
        if let Some(provider) = settings.clone() {
            let listener_catalog = catalog.clone();
            context
                .on::<ConfigChanged>(
                    Listener::observer(move |_, _change: SettingsChange| {
                        let provider = provider.clone();
                        let catalog = listener_catalog.clone();
                        async move {
                            refresh_settings(&provider, &catalog).await;
                            Ok::<(), CallbackError>(())
                        }
                    })
                    .options(ListenerOptions::global()),
                )
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
        }

        // 配置应用之后再发布目录：Skill 工具的插件在目录发布后立即读取技能
        // 搜索的开关，决定是否注册 `skill_search` 工具，此时开关必须已经就绪。
        context
            .provide(catalog.clone())
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;

        // 先为“退役目录”的任务留一份目录句柄：下面的轮询任务会取得 `catalog`
        // 的所有权，之后就不能再从这里复制了。
        let catalogue = catalog.clone();
        // 只有当注册表已经发布时才贡献 `/<skillname>`。
        // 轮询任务持有同步器，因而持有所有注册句柄：
        // 释放插件时会取消该任务，句柄随之 drop，
        // 本插件注册的所有命令随之注销。
        let mut slash = None;
        if let Ok(registry) =
            context.service_snapshot::<skill_command_contracts::SlashCommandRegistryService>()
        {
            let sync = Arc::new(crate::slash::SkillSlashSync::new());
            // 目录扫描在阻塞线程池上完成，不占 Tokio 的执行线程。
            if let Some(skills) = crate::slash::SkillSlashSync::snapshot(catalog.clone()).await {
                sync.sync(&registry, &catalog, skills);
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
                                if let Some(skills) =
                                    crate::slash::SkillSlashSync::snapshot(polling_catalog.clone()).await
                                {
                                    polling_sync.sync(&polling_registry, &polling_catalog, skills);
                                }
                            }
                        }
                    }
                })
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
            slash = Some((registry, sync));
        }
        // `server.reload`：重新读取配置项、让斜杠命令立即与目录对齐，并报告
        // 重新扫描的结果，见 `reload` 模块。
        crate::reload::mount(
            &context,
            crate::reload::ReloadSources {
                catalog: catalog.clone(),
                settings,
                slash,
            },
        )?;
        // 退役目录：撤销它改写状态的资格。目录的句柄可能仍被调用方持有，
        // 它的内存里是一份旧的状态，仍允许写入的话会覆盖新一代目录已经
        // 写入状态文件的状态。这一步不依赖斜杠注册表是否存在。
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                catalogue.retire();
            })
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
        Ok(())
    }
}

impl SkillPlugin {
    /// 读取配置并应用到目录。配置模块没有挂载，或者读取失败时，目录按默认
    /// 设置工作；读取失败会记录一条日志。返回配置读取服务，供调用方监听
    /// 配置变化。
    async fn apply_settings(
        &self,
        context: &PluginRunContext,
        catalog: &Arc<skill_command_contracts::SkillCatalogService>,
    ) -> Option<configuration_and_feature_flags_contracts::services::SettingsProvider> {
        use configuration_and_feature_flags_contracts::services::{
            ConfigSchemaRegistry, SettingsProvider,
        };
        if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() {
            crate::settings::register_fields(&registry);
        }
        let provider = context
            .service_snapshot::<SettingsProvider>()
            .ok()
            .map(|provider| (*provider).clone())?;
        match crate::settings::read_skill_settings(&provider, None).await {
            Ok(settings) => {
                if let Err(error) = catalog.apply_settings(&settings) {
                    tracing::warn!(error = %error, "skill settings could not be applied");
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "skill settings could not be read");
            }
        }
        Some(provider)
    }
}

/// 配置变化后重新读取技能的设置并应用到目录。
async fn refresh_settings(
    provider: &configuration_and_feature_flags_contracts::services::SettingsProvider,
    catalog: &Arc<skill_command_contracts::SkillCatalogService>,
) {
    match crate::settings::read_skill_settings(provider, None).await {
        Ok(settings) => {
            if let Err(error) = catalog.apply_settings(&settings) {
                tracing::warn!(error = %error, "skill settings could not be applied");
            }
        }
        Err(error) => {
            tracing::warn!(error = %error, "skill settings could not be read");
        }
    }
}

mod factory;
pub use factory::{Activation, Factory};
