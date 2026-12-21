//! 命令目录：文件型提示词命令的发现、合并和查找，以及围绕它的接口、
//! 斜杠命令同步、重载和命令定义的钩子。
//!
//! 命令目录与技能目录（上一级的 `catalog` 模块）是两份互相独立的目录，各自
//! 的来源和裁决规则保持不变：命令的子目录映射到 `:` 命名空间，项目级来源
//! 从工作目录逐级向上，到用户主目录之前停止；技能的启用状态和使用记录等
//! 只属于技能目录。两个目录不共用数据模型，只共用文件解析
//! （`codeagent_extension_assets`）和兼容来源的开关。
//!
//! 命令目录由技能插件在配置带有命令配置时创建和发布
//! （见 [`crate::SkillConfig::with_commands`]）；配置为空时这个模块的任何
//! 代码都不运行。

mod catalog;
pub(crate) mod hook_definitions;
pub(crate) mod http;
pub(crate) mod reload;
pub(crate) mod slash;

use cordis_plugin_sdk::PluginRunContext;
use skill_command_contracts::CommandCatalogService;
use skill_command_contracts::{ExtensionError, SlashCommandRegistryService};
use std::sync::Arc;

pub use catalog::{CommandCatalog, CommandConfig, FileSystemCommandProvider};
pub use slash::CommandSlashSync;

/// 插件激活时创建的命令目录：具体的目录，以及由它发布给其他插件的 Service。
pub(crate) struct Commands {
    /// 具体的命令目录。钩子的收集要读取现有清单并应用修改，Service 没有
    /// 提供这两项，所以另外保存这一份。
    catalogue: Arc<CommandCatalog>,
    /// 已发布的命令目录。
    pub(crate) service: Arc<CommandCatalogService>,
}

/// 按配置创建命令目录，并把文件头里的钩子的查找方式交给它。目录此时还没有
/// 发布；兼容来源的开关与技能目录共用同一份，设置文件变化后两边一起刷新。
pub(crate) fn open(
    context: &PluginRunContext,
    config: &CommandConfig,
    compat_flags: Arc<codeagent_extension_assets::CompatFlags>,
) -> Result<Commands, ExtensionError> {
    let catalogue = Arc::new(CommandCatalog::load_with_compat(config, compat_flags)?);
    // 文件头里的钩子在命令被加载时登记。钩子插件晚于本插件挂载，所以这里
    // 只留下查找钩子服务的方式，登记时再查找。
    catalogue
        .frontmatter_hooks()
        .set_hook_lookup(skill_command_contracts::lookup_hook_service(
            &context.context().clone(),
        ));
    let service = Arc::new(CommandCatalogService::from_shared(catalogue.clone()));
    Ok(Commands { catalogue, service })
}

/// 启动命令的斜杠命令同步：注册表已发布时先让注册表与目录对齐一次，再由
/// 每秒一次的轮询保持对齐。返回注册表和同步器，重载命令时用它们立即对齐；
/// 注册表没有挂载时返回 `None`。
///
/// 登记句柄由轮询任务持有，任务随插件代次取消而结束，命令随之注销。
pub(crate) async fn start_slash_sync(
    context: &PluginRunContext,
    catalog: Arc<CommandCatalogService>,
) -> Result<Option<(Arc<SlashCommandRegistryService>, Arc<CommandSlashSync>)>, ExtensionError> {
    let Ok(registry) = context.service_snapshot::<SlashCommandRegistryService>() else {
        return Ok(None);
    };
    let sync = Arc::new(
        CommandSlashSync::new()
            .with_inline(Arc::new(crate::plugin::inline_shell(context)))
            .with_subtasks(Arc::new(skill_command_contracts::BackgroundSubtasks::new(
                context.context().clone(),
            ))),
    );
    // 目录扫描在阻塞线程池上完成，不占 Tokio 的执行线程。
    if let Some(commands) = CommandSlashSync::snapshot(catalog.clone()).await {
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
                    _ = tokio::time::sleep(crate::plugin::SLASH_SYNC_INTERVAL) => {
                        if let Some(commands) = CommandSlashSync::snapshot(polling_catalog.clone()).await
                        {
                            polling_sync.sync(&polling_registry, &polling_catalog, commands);
                        }
                    }
                }
            }
        })
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    Ok(Some((registry, sync)))
}

/// 命令定义的钩子和 `commands` 类型的重载：启动后收集一次钩子的修改，配置
/// 变化后重新收集；重载命令时重新扫描、重新收集，并让斜杠命令立即与目录对齐。
/// `slash` 是 [`start_slash_sync`] 的结果，注册表没有挂载时为空。
pub(crate) fn mount_hooks_and_reload(
    context: &PluginRunContext,
    commands: &Commands,
    slash: Option<(Arc<SlashCommandRegistryService>, Arc<CommandSlashSync>)>,
) -> Result<(), ExtensionError> {
    let hooks = Arc::new(hook_definitions::HookSource::new(
        context,
        Arc::clone(&commands.catalogue),
    ));
    hook_definitions::mount(context, Arc::clone(&hooks))?;
    reload::mount(
        context,
        reload::ReloadSources {
            catalog: Arc::clone(&commands.service),
            slash,
            hooks,
        },
    )
}

/// 退役目录：撤销它删除文件的资格。目录的句柄可能仍被调用方持有，而新一代
/// 的目录正在使用同一个目录下的资产，旧句柄如果还能删除文件，就会把新一代
/// 正在使用的资产删掉。这一步不依赖斜杠注册表是否存在。
pub(crate) fn retire_on_cancel(
    context: &PluginRunContext,
    catalog: Arc<CommandCatalogService>,
) -> Result<(), ExtensionError> {
    let cancellation = context.cancellation();
    context
        .spawn_task(async move {
            cancellation.cancelled().await;
            catalog.retire();
        })
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    Ok(())
}
