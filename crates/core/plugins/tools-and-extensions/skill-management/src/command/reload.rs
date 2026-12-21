//! `server.reload` 的订阅者：重载命令时让斜杠命令注册表立即与目录对齐，并
//! 报告一次重新扫描的结果。
//!
//! 文件型来源在每次查询时都重新扫描，命令本身的增删改不需要重载就能看到。
//! 有延迟的是斜杠命令注册表：平时由每秒一次的轮询同步，重载让它立即对齐。
//!
//! 只统计基础来源（用户级、项目本地、扩展配置目录和项目级）的命令。插件
//! 携带的命令由 `plugins` 类型的重载负责，两边不会重复计数。

use super::slash::CommandSlashSync;
use cordis_plugin_sdk::{Listener, PluginRunContext};
use core_runtime_services::server_lifecycle::{ReloadPartResult, ReloadRequested, ReloadType};
use skill_command_contracts::SlashCommandRegistryService;
use skill_command_contracts::{CommandCatalogService, ExtensionError, ExtensionScope};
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
    /// 已发布的命令目录。
    pub(crate) catalog: Arc<CommandCatalogService>,
    /// 斜杠命令注册表和同步器；注册表没有挂载时为空。
    pub(crate) slash: Option<(Arc<SlashCommandRegistryService>, Arc<CommandSlashSync>)>,
    /// 命令定义的钩子。重载时重新收集一次，让钩子看到重载后的清单。
    pub(crate) hooks: Arc<super::hook_definitions::HookSource>,
}

/// 注册命令重载的监听；监听句柄由插件代次持有，退役时随上下文撤销。
pub(crate) fn mount(
    context: &PluginRunContext,
    sources: ReloadSources,
) -> Result<(), ExtensionError> {
    let sources = Arc::new(sources);
    context
        .on(Listener::<ReloadRequested>::responder(move |_, request| {
            let sources = Arc::clone(&sources);
            async move {
                if request.target != ReloadType::Commands {
                    return Ok(None);
                }
                Ok(Some(reload(&sources, request.directory.as_deref()).await))
            }
        }))
        .map(|_| ())
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))
}

/// 重载命令。发现数是重扫后基础来源里的命令数量（同名裁决后只计一次）；
/// 没能加载的候选文件、扫描本身失败的各计一次失败。
///
/// 扫描在阻塞线程池上完成，不占 Tokio 的执行线程。
async fn reload(sources: &ReloadSources, directory: Option<&Path>) -> ReloadPartResult {
    let mut result = ReloadPartResult::default();
    let catalog = Arc::clone(&sources.catalog);
    let directory = directory.map(std::path::PathBuf::from);
    let scan =
        tokio::task::spawn_blocking(move || catalog.rescan_at(&BASE_SCOPES, directory.as_deref()))
            .await;
    match scan {
        Ok(Ok(scan)) => {
            result.success = u64::try_from(scan.found.len()).unwrap_or(u64::MAX);
            result.failed = u64::try_from(scan.skipped.len()).unwrap_or(u64::MAX);
            result.errors.extend(
                scan.skipped
                    .iter()
                    .map(|(entry, reason)| format!("{entry} could not be loaded: {reason}")),
            );
        }
        Ok(Err(error)) => {
            result.failed = 1;
            result
                .errors
                .push(format!("commands could not be rescanned: {error}"));
        }
        Err(error) => {
            result.failed = 1;
            result
                .errors
                .push(format!("the command rescan task failed: {error}"));
        }
    }

    // 重新收集命令定义的钩子：钩子看到的是重载后的清单。收集失败时保留上一次
    // 的修改，不影响重载的结果。
    super::hook_definitions::collect(&sources.hooks).await;

    // 斜杠命令立即与目录对齐，不等下一次轮询。
    if let Some((registry, sync)) = &sources.slash
        && let Some(commands) = CommandSlashSync::snapshot(Arc::clone(&sources.catalog)).await
    {
        sync.sync(registry, &sources.catalog, commands);
    }
    result
}
