//! 文件型技能目录的 Cordis 适配器。

use crate::builtin::{BuiltinRegistry, BuiltinSkillProvider, Probes};
use crate::usage_store::ConfigUsageStore;
use crate::{SkillCatalog, SkillConfig};
use configuration_and_feature_flags_contracts::services::{
    ChangeOrigin, ChangeTarget, ConfigChanged, SettingsChange,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    CallbackError, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
    ServiceVisibility,
};
use core_runtime_services::http_server::HttpServerService;
use skill_command_contracts::ExtensionError;
use skill_command_contracts::lookup_hook_service;
use std::{convert::Infallible, sync::Arc, time::Duration};
use tool_execution_contracts::ToolRuntimeService;

/// 斜杠命令同步器重新读取目录的间隔。技能和命令的同步器共用。
pub(crate) const SLASH_SYNC_INTERVAL: Duration = Duration::from_secs(1);

/// 当前已连接的 MCP 服务器的名称，供内置技能核对它们必需的服务器。
///
/// MCP 插件晚于本插件挂载，所以每次询问时再查找，查找方式与
/// [`skill_command_contracts::lookup_hook_service`] 相同。
fn connected_mcp_servers(context: &cordis_plugin_sdk::Context) -> Vec<String> {
    context
        .reflect()
        .get::<mcp_contracts::McpService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .map(|mcp| {
            mcp.connected_servers()
                .into_iter()
                .map(|server| server.name)
                .collect()
        })
        .unwrap_or_default()
}

/// 技能管理插件：创建技能目录并发布服务，再把技能同步到斜杠命令注册表。
///
/// 配置带有命令配置时（见 [`SkillConfig::with_commands`]），同一个插件另外
/// 创建并发布命令目录，命令的接口、斜杠命令同步、`commands` 类型的重载和
/// 命令定义的钩子都由它完成，见 `command` 模块。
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
        // `/<skillname>` 命令；配置模块挂载时从中读取技能的配置项，并经它保存
        // 使用记录。未挂载时目录仍然正常工作，不会被阻塞。
        InjectSpec::none()
            .optional::<HttpServerService>()
            .optional::<skill_command_contracts::SlashCommandRegistryService>()
            .optional::<configuration_and_feature_flags_contracts::services::ConfigSchemaRegistry>()
            .optional::<configuration_and_feature_flags_contracts::services::SettingsProvider>()
            .optional::<configuration_and_feature_flags_contracts::services::SettingsWriter>()
            // `/context` 的 skill 明细由本域回填：事件订阅只读目录与计量服务，两者缺席时跳过。
            .optional::<context_management_contracts::context::service::ContextTokenMeterService>()
            // 模型所用的 `Skill` 工具登记在工具运行时里。两者是可选依赖：配置
            // 带有登记输入、并且它们都已发布时才登记；没有挂载时目录照常工作。
            .optional::<ToolRuntimeService>()
            .optional::<codeagent_plugin_tool_runtime::ToolSessionDiscoveryService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 随程序发布的内置技能：启动时登记，之后作为内置来源进入技能目录。
        let lookup_context = context.context().clone();
        let builtin = Arc::new(BuiltinRegistry::new(Probes {
            // 本产品还没有加载策略限制的地方：没有限制时放行。
            policy: Arc::new(crate::builtin::policies_allow_everything),
            cron_disabled: Arc::new(crate::builtin::cron_disabled_by_environment),
            connected_mcp: Arc::new(move || connected_mcp_servers(&lookup_context)),
        }));
        crate::builtin::register_all(builtin.as_ref());
        let compat_flags = Arc::new(codeagent_extension_assets::CompatFlags::default());
        let catalogue = SkillCatalog::load_with_compat(config, compat_flags.clone())?;
        catalogue.register_provider(Arc::new(BuiltinSkillProvider::new(builtin.clone())));
        // 文件头里的钩子在技能被加载时登记。钩子插件晚于本插件挂载，所以这里
        // 只留下查找钩子服务的方式，登记时再查找。
        catalogue
            .frontmatter_hooks()
            .set_hook_lookup(lookup_hook_service(&context.context().clone()));
        let catalog = Arc::new(skill_command_contracts::SkillCatalogService::new(catalogue));

        // 命令目录：与技能目录共用同一份兼容来源的开关，下面读取设置时一并刷新。
        // 命令配置为空时不创建，命令相关的接口、同步、重载和钩子也都不登记。
        let commands = match &config.commands {
            Some(config) => Some(crate::command::open(
                &context,
                config,
                Arc::clone(&compat_flags),
            )?),
            None => None,
        };

        // 配置模块挂载时，登记技能模块使用的配置项并读取它们：可见性覆盖、
        // 额外的技能目录、始终常驻的名单和技能搜索的开关。设置文件变化后重新读取。
        let settings = self.apply_settings(&context, &catalog, &compat_flags).await;
        let usage = settings
            .as_ref()
            .and_then(|provider| self.start_usage_store(&context, provider));
        if let Some(provider) = settings.clone() {
            let listener_catalog = catalog.clone();
            context
                .on::<ConfigChanged>(
                    Listener::observer(move |_, change: SettingsChange| {
                        let provider = provider.clone();
                        let catalog = listener_catalog.clone();
                        let usage = usage.clone();
                        let compat_flags = compat_flags.clone();
                        async move {
                            match change.target {
                                ChangeTarget::SettingsLayer(_) => {
                                    refresh_settings(&provider, &catalog, &compat_flags).await;
                                }
                                // 技能的配置项都在设置文件里，`~/.cac.json` 的变化只关系到
                                // 使用记录：它被其他程序改写时重新读取。
                                ChangeTarget::GlobalStore
                                    if change.origin == ChangeOrigin::ExternalChange =>
                                {
                                    if let Some(usage) = &usage {
                                        usage.refresh();
                                    }
                                }
                                ChangeTarget::GlobalStore => (),
                            }
                            Ok::<(), CallbackError>(())
                        }
                    })
                    .options(ListenerOptions::global()),
                )
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
        }

        // 配置应用之后再发布目录：下面登记 `skill_search` 工具时读取技能搜索
        // 的开关，此时开关必须已经就绪。
        context
            .provide(catalog.clone())
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
        // 命令目录由同一个插件发布：一个插件可以发布多个服务，每次 `provide`
        // 按服务的类型分别登记。命令目录排在技能目录之后发布，与合并前技能
        // 插件先于命令插件挂载的顺序一致。
        if let Some(commands) = &commands {
            context
                .provide(Arc::clone(&commands.service))
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
        }
        // 模型加载技能和命令所用的两个工具随本代次登记；登记失败即激活失败，
        // 避免出现“目录已发布但模型所用的工具缺失”的半就绪状态。
        if let Some(tool) = &config.tool {
            mount_skill_tool(&context, tool, &catalog, commands.as_ref())?;
        }
        // 技能的 HTTP 边界随本代次登记：目录与路由由同一个插件拥有，
        // 登记失败即激活失败，避免出现“目录已发布但接口缺失”的半就绪状态。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http
                .registrar_for(&context)
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
            crate::http::register(&context, &registrar, catalog.clone())
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
            // 命令的接口紧随技能的登记，顺序与合并前宿主的路由表一致。
            if let Some(commands) = &commands {
                crate::command::http::register(&context, &registrar, Arc::clone(&commands.service))
                    .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
            }
        }
        // 条件技能：读写文件的工具开始执行时，激活路径匹配的技能，见 `conditional`。
        crate::conditional::mount(&context, Arc::clone(&catalog))?;
        // 工具限制：每次模型请求之前，从工具清单里去掉被执行的技能或命令禁用的
        // 工具，见 `tool_policy`。
        crate::tool_policy::mount(&context)?;
        // `/context` 的 skill 明细：订阅分析的 waterfall，用本域目录补齐 skill_info。
        crate::analyze_details::mount(&context, &catalog)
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
            let sync = Arc::new(
                crate::slash::SkillSlashSync::new()
                    .with_builtin(builtin)
                    .with_inline(Arc::new(inline_shell(&context)))
                    .with_subtasks(Arc::new(skill_command_contracts::BackgroundSubtasks::new(
                        context.context().clone(),
                    ))),
            );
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
        // 命令的斜杠命令同步排在技能的之后：同名的技能和命令，注册表保留先
        // 登记的一方，与合并前技能插件先于命令插件挂载的结果一致。
        let command_slash = match &commands {
            Some(commands) => {
                crate::command::start_slash_sync(&context, Arc::clone(&commands.service)).await?
            }
            None => None,
        };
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
        // 命令一侧的其余部分：命令定义的钩子、`commands` 类型的重载（另一个
        // 监听，只应答这个类型），以及退役时撤销命令目录删除文件的资格。
        if let Some(commands) = &commands {
            crate::command::mount_hooks_and_reload(&context, commands, command_slash)?;
            crate::command::retire_on_cancel(&context, Arc::clone(&commands.service))?;
        }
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
        compat_flags: &Arc<codeagent_extension_assets::CompatFlags>,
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
                    agent_telemetry::event!(Warn, "skill settings could not be applied");
                    tracing::warn!(error = %error, "skill settings could not be applied");
                }
                skill_command_contracts::set_enabled(settings.inline_shell);
            }
            Err(error) => {
                agent_telemetry::event!(Warn, "skill settings could not be read");
                tracing::warn!(error = %error, "skill settings could not be read");
            }
        }
        match crate::settings::read_compat_settings(&provider, None).await {
            Ok(effective) => compat_flags.apply(&effective),
            Err(_) => {
                agent_telemetry::event!(Warn, "compatibility asset settings could not be read");
                tracing::warn!("compatibility asset settings could not be read")
            }
        }
        Some(provider)
    }

    /// 配置模块可以写入时，提供使用记录的存储并让它在后台运行。使用记录由
    /// 技能和命令两个目录的同步代码触发（模型经 `Skill` 工具加载资产时的记录
    /// 也出自这里），两个目录现在都由技能插件提供。
    fn start_usage_store(
        &self,
        context: &PluginRunContext,
        provider: &configuration_and_feature_flags_contracts::services::SettingsProvider,
    ) -> Option<Arc<ConfigUsageStore>> {
        use configuration_and_feature_flags_contracts::services::SettingsWriter;
        let writer = context.service_snapshot::<SettingsWriter>().ok()?;
        let store = ConfigUsageStore::new(
            provider.for_owner(crate::settings::REGISTRANT),
            (*writer).clone().for_owner(crate::settings::REGISTRANT),
            crate::usage_store::default_legacy_file(),
        );
        codeagent_extension_assets::usage::install_store(store.clone());
        if let Err(error) = context.spawn_task(store.clone().run()) {
            agent_telemetry::event!(Warn, "the skill usage store cannot be started");
            tracing::warn!(%error, "the skill usage store cannot be started");
            codeagent_extension_assets::usage::remove_store(store.clone());
            return None;
        }
        // 退役时撤下这个存储：后台任务随之结束，之后的调用不必再向它发出请求。
        let retiring: Arc<dyn codeagent_extension_assets::usage::UsageStore> = store.clone();
        context
            .defer("retire the skill usage store", move || {
                let retiring = retiring.clone();
                async move {
                    codeagent_extension_assets::usage::remove_store(retiring);
                    Ok::<(), std::convert::Infallible>(())
                }
            })
            .map_err(|error| {
                agent_telemetry::event!(Warn, "the skill usage store cannot be retired");
                tracing::warn!(%error, "the skill usage store cannot be retired")
            })
            .ok();
        Some(store)
    }
}

/// 配置变化后重新读取技能的设置并应用到目录。
async fn refresh_settings(
    provider: &configuration_and_feature_flags_contracts::services::SettingsProvider,
    catalog: &Arc<skill_command_contracts::SkillCatalogService>,
    compat_flags: &Arc<codeagent_extension_assets::CompatFlags>,
) {
    match crate::settings::read_skill_settings(provider, None).await {
        Ok(settings) => {
            if let Err(error) = catalog.apply_settings(&settings) {
                agent_telemetry::event!(Warn, "skill settings could not be applied");
                tracing::warn!(error = %error, "skill settings could not be applied");
            }
            skill_command_contracts::set_enabled(settings.inline_shell);
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "skill settings could not be read");
            tracing::warn!(error = %error, "skill settings could not be read");
        }
    }
    match crate::settings::read_compat_settings(provider, None).await {
        Ok(effective) => compat_flags.apply(&effective),
        Err(_) => {
            agent_telemetry::event!(Warn, "compatibility asset settings could not be read");
            tracing::warn!("compatibility asset settings could not be read")
        }
    }
}

/// 执行正文里的内联命令的组件。命令执行服务可能晚于本插件挂载，所以只在
/// 这里留下查找它的方式，执行时再查找。技能和命令的斜杠命令共用。
pub(crate) fn inline_shell(context: &PluginRunContext) -> skill_command_contracts::InlineShell {
    skill_command_contracts::InlineShell::new(skill_command_contracts::lookup_shell_service(
        &context.context().clone(),
    ))
}

/// 把 `Skill` 工具，以及开启技能搜索时的 `skill_search` 工具，登记到工具运行时。
///
/// 工具运行时或它的发现入口没有发布时不登记，目录照常工作。技能目录就是
/// 本插件发布的目录。命令目录分两种情况：本插件一并发布它时（`commands`，
/// 见 [`SkillConfig::with_commands`]）直接交给两个工具；没有发布时保持按需
/// 查找，与斜杠命令注册表一样在每次调用时从已发布的服务里取，有命令目录
/// 就服务命令，没有就只服务技能。
fn mount_skill_tool(
    context: &PluginRunContext,
    config: &crate::SkillToolConfig,
    catalog: &Arc<skill_command_contracts::SkillCatalogService>,
    commands: Option<&crate::command::Commands>,
) -> Result<(), ExtensionError> {
    let (Ok(runtime), Ok(discovery)) = (
        context.service_snapshot::<ToolRuntimeService>(),
        context.service_snapshot::<codeagent_plugin_tool_runtime::ToolSessionDiscoveryService>(),
    ) else {
        agent_telemetry::event!(
            Warn,
            "the tool runtime is not mounted; the Skill tool is not registered",
        );
        tracing::warn!("the tool runtime is not mounted; the Skill tool is not registered");
        return Ok(());
    };
    let mut sources = crate::Sources::looking_up_later(context.context().clone())
        .with_skills((**catalog).clone());
    if let Some(commands) = commands {
        sources = sources.with_commands((*commands.service).clone());
    }
    // 资产正文里的内联命令在正文交给模型之前执行，见 `inline_shell`。
    let registrations = crate::register_with_inline(
        &runtime,
        &discovery,
        config,
        sources,
        Some(inline_shell(context)),
        Some(context.context().clone()),
    )
    .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    // 登记句柄归与 fiber 同寿命的任务所有，fiber 释放时随任务一起释放。
    let cancellation = context.cancellation();
    context
        .spawn_task(async move {
            cancellation.cancelled().await;
            drop(registrations);
        })
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    Ok(())
}

mod factory;
pub use factory::{Activation, Factory};
