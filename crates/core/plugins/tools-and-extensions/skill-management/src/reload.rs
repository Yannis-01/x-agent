//! `server.reload` 的订阅者：重载技能时重新读取技能的配置项，让斜杠命令
//! 注册表立即与目录对齐，并报告一次重新扫描的结果。
//!
//! 文件型来源在每次查询时都重新扫描，资产本身的增删改不需要重载就能看到。
//! 有延迟的是另外两处状态：技能的配置项（平时由配置模块的变更通知刷新）
//! 和斜杠命令注册表（平时由每秒一次的轮询同步）。重载让它们立即生效，并把
//! 目录里没能加载的候选文件报告给调用方。
//!
//! 只统计基础来源（用户级、项目本地、扩展配置目录和项目级）的技能。插件
//! 携带的技能由 `plugins` 类型的重载负责，两边不会重复计数。

use crate::slash::SkillSlashSync;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use cordis_plugin_sdk::{Listener, PluginRunContext};
use core_runtime_services::server_lifecycle::{ReloadPartResult, ReloadRequested, ReloadType};
use skill_command_contracts::SlashCommandRegistryService;
use skill_command_contracts::{ExtensionError, ExtensionScope, SkillCatalogService};
use std::path::Path;
use std::sync::Arc;

/// 重载时统计的来源：用户级、项目本地、扩展配置目录和项目级。
const BASE_SCOPES: [ExtensionScope; 4] = [
    ExtensionScope::User,
    ExtensionScope::Local,
    ExtensionScope::Additional,
    ExtensionScope::Project,
];

/// 订阅重载需要的句柄。
pub(crate) struct ReloadSources {
    /// 已发布的技能目录。
    pub(crate) catalog: Arc<SkillCatalogService>,
    /// 配置模块的读取入口；配置模块没有挂载时为空。
    pub(crate) settings: Option<SettingsProvider>,
    /// 斜杠命令注册表和同步器；注册表没有挂载时为空。
    pub(crate) slash: Option<(Arc<SlashCommandRegistryService>, Arc<SkillSlashSync>)>,
}

/// 注册技能重载的监听；监听句柄由插件代次持有，退役时随上下文撤销。
pub(crate) fn mount(
    context: &PluginRunContext,
    sources: ReloadSources,
) -> Result<(), ExtensionError> {
    let sources = Arc::new(sources);
    context
        .on(Listener::<ReloadRequested>::responder(move |_, request| {
            let sources = Arc::clone(&sources);
            async move {
                if request.target != ReloadType::Skills {
                    return Ok(None);
                }
                Ok(Some(reload(&sources, request.directory.as_deref()).await))
            }
        }))
        .map(|_| ())
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))
}

/// 重载技能。发现数是重扫后基础来源里的技能数量（同名裁决后只计一次）；
/// 没能加载的候选文件、读取或应用配置失败的各计一次失败。
async fn reload(sources: &ReloadSources, directory: Option<&Path>) -> ReloadPartResult {
    let mut result = ReloadPartResult::default();

    // 配置项：可见性覆盖、额外的技能目录、常驻名单和技能搜索的开关。
    // 应用配置的同时会让常驻名单的缓存失效。
    if let Some(provider) = &sources.settings {
        match crate::settings::read_skill_settings(provider, None).await {
            Ok(settings) => {
                if let Err(error) = sources.catalog.apply_settings(&settings) {
                    result.failed = result.failed.saturating_add(1);
                    result
                        .errors
                        .push(format!("skill settings could not be applied: {error}"));
                }
            }
            Err(error) => {
                result.failed = result.failed.saturating_add(1);
                result
                    .errors
                    .push(format!("skill settings could not be read: {error}"));
            }
        }
    }

    // 重新扫描在阻塞线程池上完成，不占 Tokio 的执行线程。
    let catalog = Arc::clone(&sources.catalog);
    let directory = directory.map(std::path::PathBuf::from);
    let scan =
        tokio::task::spawn_blocking(move || catalog.rescan_at(&BASE_SCOPES, directory.as_deref()))
            .await;
    match scan {
        Ok(Ok(scan)) => {
            result.success = u64::try_from(scan.found.len()).unwrap_or(u64::MAX);
            result.failed = result
                .failed
                .saturating_add(u64::try_from(scan.skipped.len()).unwrap_or(u64::MAX));
            result.errors.extend(
                scan.skipped
                    .iter()
                    .map(|(entry, reason)| format!("{entry} could not be loaded: {reason}")),
            );
        }
        Ok(Err(error)) => {
            result.failed = result.failed.saturating_add(1);
            result
                .errors
                .push(format!("skills could not be rescanned: {error}"));
        }
        Err(error) => {
            result.failed = result.failed.saturating_add(1);
            result
                .errors
                .push(format!("the skill rescan task failed: {error}"));
        }
    }

    // 斜杠命令立即与目录对齐，不等下一次轮询。
    if let Some((registry, sync)) = &sources.slash
        && let Some(skills) = SkillSlashSync::snapshot(Arc::clone(&sources.catalog)).await
    {
        sync.sync(registry, &sources.catalog, skills);
    }
    result
}
