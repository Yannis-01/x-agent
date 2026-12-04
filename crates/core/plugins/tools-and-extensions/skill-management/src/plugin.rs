//! 文件型技能目录的 Cordis 适配器。

use crate::{SkillCatalog, SkillConfig};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use skill_command_contracts::ExtensionError;
use std::{convert::Infallible, sync::Arc, time::Duration};

/// 斜杠命令同步器重新读取目录的间隔。
const SLASH_SYNC_INTERVAL: Duration = Duration::from_secs(1);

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
        // 斜杠命令注册表是可选依赖：挂载时本插件
        // 贡献 `/<skillname>` 命令；未挂载时目录仍然
        // 正常工作，不会被阻塞。
        InjectSpec::none().optional::<skill_command_contracts::SlashCommandRegistryService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let catalog = Arc::new(skill_command_contracts::SkillCatalogService::new(
            SkillCatalog::load(config)?,
        ));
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
        if let Ok(registry) =
            context.service_snapshot::<skill_command_contracts::SlashCommandRegistryService>()
        {
            let sync = Arc::new(crate::slash::SkillSlashSync::new());
            // 目录扫描在阻塞线程池上完成，不占 Tokio 的执行线程。
            if let Some(skills) = crate::slash::SkillSlashSync::snapshot(catalog.clone()).await {
                sync.sync(&registry, &catalog, skills);
            }
            let cancellation = context.cancellation();
            context
                .spawn_task(async move {
                    loop {
                        tokio::select! {
                            biased;
                            () = cancellation.cancelled() => break,
                            _ = tokio::time::sleep(SLASH_SYNC_INTERVAL) => {
                                if let Some(skills) =
                                    crate::slash::SkillSlashSync::snapshot(catalog.clone()).await
                                {
                                    sync.sync(&registry, &catalog, skills);
                                }
                            }
                        }
                    }
                })
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
        }
        // 退役目录：撤销它改写启停状态的资格。目录的句柄可能仍被调用方持有，
        // 它的内存里是一份旧的禁用集合，仍允许写入的话会覆盖新一代目录已经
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

mod factory;
pub use factory::{Activation, Factory};
