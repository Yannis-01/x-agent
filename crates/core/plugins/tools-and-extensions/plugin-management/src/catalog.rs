//! 插件目录：安装记录、市场注册表和启用状态的所有者。
//!
//! 它实现插件管理的后端端口。每次操作都重新读取记录文件，不在内存里保存
//! 副本；会改动状态的操作串行执行。状态每改动一次，都按新的状态重新登记
//! 插件携带的技能、命令、子代理和 MCP 服务器。

use crate::builtin;
use crate::config::{PluginConfig, normalize_path, now, same_path};
use crate::install;
use crate::manifest::{self, normalize_version, validate_name};
use crate::marketplace::{self, LocalSource};
use crate::mcp::{McpDeclarations, PluginDirectories};
use crate::providers::{ComponentCatalogs, PluginInstance, Registrations};
use crate::settings::{EnabledLayers, SettingsAccess};
use crate::store::{InstallEntry, InstalledRecords, MarketplaceRecord, MarketplaceRegistry};
use core_runtime_services::server_lifecycle::ReloadScope;
use mcp_contracts::{McpToolOverride, McpTransportConfig};
use plugin_management_contracts::{
    AddMarketplaceRequest, AddedMarketplace, BUILTIN_MARKETPLACE, DIRECTORY_SOURCE, EnabledReport,
    FILE_SOURCE, InstallReport, InstallRequest, InstalledPlugin, MarketplaceDetail,
    MarketplaceManifest, MarketplacePlugin, MarketplacePluginEntry, MarketplaceSource,
    MarketplaceSummary, PluginComponents, PluginDependency, PluginDetail, PluginError,
    PluginExtensionFailure, PluginExtensionReport, PluginFuture, PluginListFilter,
    PluginManagementBackend, PluginManifest, PluginScope, PluginStatus, RemoveReport,
    RemoveRequest, RemovedMarketplace, SetEnabledRequest, plugin_id, split_plugin_id,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// 一个安装对应的插件在磁盘上的情况。
struct LoadedPlugin {
    manifest: Option<PluginManifest>,
    components: PluginComponents,
    errors: Vec<String>,
}

/// 一次重新登记的结果：各个安装的范围，以及加载失败的安装和原因。
#[derive(Default)]
struct Reconciled {
    /// 重新登记成功的安装及其范围。
    refreshed: Vec<PluginScope>,
    /// 加载失败的安装：插件标识、范围和原因。
    failures: Vec<(String, PluginScope, String)>,
}

/// 一次重载的结果，对应 `server.reload` 里 `plugins` 类型的那一项。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginReloaded {
    /// 重新登记成功的插件数：已启用、并且清单和组件都能读取的安装。
    pub refreshed: u64,
    /// 加载失败的插件数。
    pub failed: u64,
    /// 加载失败的插件及原因。
    pub errors: Vec<String>,
    /// 扩展脚本失败的个数。
    pub extension_failed: u64,
    /// 扩展脚本失败的身份与原因。
    pub extension_errors: Vec<String>,
}

/// 扩展失败在重载报告里的写法：插件身份、文件、阶段与原因。
fn extension_error(failure: &PluginExtensionFailure) -> String {
    format!(
        "{}@{}:{}:{} {} [{}]: {}",
        failure.plugin,
        failure.marketplace,
        failure.version,
        failure.scope,
        failure.file,
        failure.stage.as_str(),
        failure.reason
    )
}

/// 一台已经登记到 MCP 模块的服务器。
#[derive(Clone, Debug, Eq, PartialEq)]
struct RegisteredMcp {
    /// 所属插件的标识。
    id: String,
    /// 清单里的插件名称，用来组成登记名。
    plugin: String,
    /// 不带前缀的服务器名称。
    server: String,
    /// 登记时的传输参数。
    transport: McpTransportConfig,
    /// 登记时对单个工具的覆盖。
    tool_overrides: Vec<McpToolOverride>,
}

/// 一个已启用的插件里的一台 MCP 服务器，以及登记它需要的信息。
struct WantedMcp {
    /// 所属插件的标识。
    id: String,
    /// 清单里的插件名称。
    plugin: String,
    /// 不带前缀的服务器名称。
    server: String,
    /// 服务器的声明。
    declarations: McpDeclarations,
    /// 变量所指向的目录。
    directories: PluginDirectories,
}

impl WantedMcp {
    /// 登记到 MCP 模块时使用的名称。
    fn name(&self) -> String {
        McpDeclarations::registered_name(&self.plugin, &self.server)
    }
}

/// 从安装目录读取清单并找出组件。清单缺失或者不合法时记录原因。
///
/// MCP 服务器在这里只检查配置是否合法并列出名称；登记到 MCP 模块在插件启用
/// 之后进行，见 [`PluginCatalog::reconcile_mcp`]。
fn load_installed(config: &PluginConfig, id: &str, entry: &InstallEntry) -> LoadedPlugin {
    match manifest::read_plugin_manifest(&entry.install_path) {
        Ok(manifest) => {
            let (mut components, mut errors) =
                manifest::discover_components(&entry.install_path, &manifest);
            let (name, marketplace) = split_plugin_id(id).unwrap_or((manifest.name.as_str(), ""));
            let directories = PluginDirectories {
                root: entry.install_path.clone(),
                data: config.data_dir(marketplace, name),
            };
            let declarations = McpDeclarations::load(&entry.install_path, &manifest);
            let mut servers = Vec::new();
            for server in declarations.names() {
                match declarations.transport(server, &directories) {
                    Ok(_) => servers.push(McpDeclarations::registered_name(&manifest.name, server)),
                    Err(reason) => errors.push(format!(
                        "MCP server \"{server}\" cannot be registered: {reason}"
                    )),
                }
            }
            components.mcp_servers = servers;
            LoadedPlugin {
                manifest: Some(manifest),
                components,
                errors,
            }
        }
        Err(error) => LoadedPlugin {
            manifest: None,
            components: PluginComponents::default(),
            errors: vec![error.to_string()],
        },
    }
}

/// 一份安装是否对 `directory` 这个项目目录可见：用户级的安装处处可见，
/// 项目级和项目本地的安装只在它绑定的项目里可见。
fn is_visible(entry: &InstallEntry, directory: &Path) -> bool {
    !entry.scope.belongs_to_project()
        || entry
            .project_path
            .as_deref()
            .is_some_and(|project| same_path(project, directory))
}

/// 一个插件在 `directory` 里生效的那一份安装：`scope` 指定时取该范围的安装，
/// 否则取可见的安装里优先级最高的一份。
fn effective_entry<'a>(
    records: &'a InstalledRecords,
    id: &str,
    scope: Option<PluginScope>,
    directory: &Path,
) -> Option<&'a InstallEntry> {
    records
        .entries(id)
        .iter()
        .filter(|entry| scope.is_none_or(|scope| scope == entry.scope))
        .filter(|entry| is_visible(entry, directory))
        .max_by_key(|entry| entry.scope.priority())
}

/// 一份安装对应的插件在列表里的情况。
fn item(
    id: &str,
    entry: &InstallEntry,
    loaded: &LoadedPlugin,
    layers: &EnabledLayers,
) -> InstalledPlugin {
    let (name, marketplace) = split_plugin_id(id)
        .map(|(name, marketplace)| (name.to_owned(), marketplace.to_owned()))
        .unwrap_or_else(|| (id.to_owned(), String::new()));
    let enabled = layers.is_enabled(id);
    let status = if loaded.errors.is_empty() {
        if enabled {
            PluginStatus::Enabled
        } else {
            PluginStatus::Disabled
        }
    } else {
        PluginStatus::Failed
    };
    InstalledPlugin {
        id: id.to_owned(),
        name: loaded
            .manifest
            .as_ref()
            .map_or(name, |manifest| manifest.name.clone()),
        marketplace,
        version: entry.version.clone(),
        scope: entry.scope,
        enabled,
        is_builtin: false,
        install_path: entry.install_path.clone(),
        installed_at: Some(entry.installed_at.clone()),
        last_updated: Some(entry.last_updated.clone()),
        project_path: entry.project_path.clone(),
        mcp_servers: loaded.components.mcp_servers.clone(),
        errors: loaded.errors.clone(),
        status,
    }
}

/// 一个插件标识是否指向内置插件，是时返回它的名称。
fn builtin_name(plugin_id: &str) -> Option<&str> {
    split_plugin_id(plugin_id).and_then(|(name, marketplace)| {
        (marketplace == BUILTIN_MARKETPLACE && builtin::BUILTIN_LSP_PLUGINS.contains(&name))
            .then_some(name)
    })
}

fn matches(item: &InstalledPlugin, filter: &PluginListFilter) -> bool {
    let search = filter
        .search
        .as_deref()
        .map(str::trim)
        .filter(|query| !query.is_empty());
    if let Some(query) = search {
        let query = query.to_lowercase();
        if !item.id.to_lowercase().contains(&query) && !item.name.to_lowercase().contains(&query) {
            return false;
        }
    }
    filter.scope.is_none_or(|scope| item.scope == scope)
        && filter.status.is_none_or(|status| item.status == status)
        && filter
            .builtin
            .is_none_or(|builtin| item.is_builtin == builtin)
}

/// 本地的市场来源在注册表里的写法：类型加上市场的根目录。
fn record_source(source: &LocalSource) -> MarketplaceSource {
    MarketplaceSource {
        source: match source {
            LocalSource::Directory { .. } => DIRECTORY_SOURCE,
            LocalSource::File { .. } => FILE_SOURCE,
        }
        .to_owned(),
        path: Some(source.root().to_string_lossy().replace('\\', "/")),
        url: None,
        repo: None,
    }
}

fn summary(name: &str, record: &MarketplaceRecord) -> MarketplaceSummary {
    MarketplaceSummary {
        name: name.to_owned(),
        source: record.source.clone(),
        install_location: record.install_location.clone(),
        last_updated: record.last_updated.clone(),
        auto_update: record.auto_update,
    }
}

/// 插件目录。
pub struct PluginCatalog {
    pub(crate) config: PluginConfig,
    pub(crate) inline_dirs: Vec<PathBuf>,
    settings: Option<SettingsAccess>,
    catalogs: ComponentCatalogs,
    /// 串行化会改动状态的操作。
    mutation: tokio::sync::Mutex<()>,
    /// 当前登记的来源句柄。重新登记时整批替换，旧句柄随之注销。
    registrations: Mutex<Registrations>,
    /// 已经登记到 MCP 模块的服务器，登记名到它的来源和配置。
    registered_mcp: Mutex<BTreeMap<String, RegisteredMcp>>,
    /// 受管插件钩子：每个 catalog 实例一个秘密 lease，按来源记录注册 token。
    pub(crate) hook_service:
        Option<std::sync::Arc<hook_management_contracts::services::CodeAgentHooksService>>,
    pub(crate) hook_owner_lease: String,
    pub(crate) owned_hooks: Mutex<std::collections::HashMap<String, (u64, String)>>,
    /// 串行化重新登记，两次并发的登记不会交错地添加和移除服务器。
    reconciling: tokio::sync::Mutex<()>,
    /// 最近一次 reconcile 构造出的已启用实例。扩展服务可能晚于插件管理挂载，
    /// 发现服务后用这份缓存对齐扩展，不重新登记其他组件。
    instance_cache: RwLock<Vec<Arc<PluginInstance>>>,
    /// 最近一次扩展处理的结果。
    last_extension_report: Mutex<Option<PluginExtensionReport>>,
    /// 自上次重载汇报以来累积的扩展失败；轮询路径发现的失败也在这里等待汇报。
    pending_extension_failures: Mutex<Vec<PluginExtensionFailure>>,
    retired: AtomicBool,
}

impl PluginCatalog {
    /// 用插件的路径配置、可选的配置服务和接受插件来源的各个目录创建。
    pub fn new(
        config: PluginConfig,
        settings: Option<SettingsAccess>,
        catalogs: ComponentCatalogs,
    ) -> Self {
        Self {
            config,
            settings,
            catalogs,
            inline_dirs: Vec::new(),
            mutation: tokio::sync::Mutex::new(()),
            registrations: Mutex::new(Registrations::default()),
            registered_mcp: Mutex::new(BTreeMap::new()),
            hook_service: None,
            hook_owner_lease: crate::hooks::new_hook_owner_lease(),
            owned_hooks: Mutex::new(std::collections::HashMap::new()),
            reconciling: tokio::sync::Mutex::new(()),
            instance_cache: RwLock::new(Vec::new()),
            last_extension_report: Mutex::new(None),
            pending_extension_failures: Mutex::new(Vec::new()),
            retired: AtomicBool::new(false),
        }
    }

    fn ensure_active(&self) -> Result<(), PluginError> {
        if self.retired.load(Ordering::Acquire) {
            Err(PluginError::Unavailable(
                "the plugin manager has been retired".to_owned(),
            ))
        } else {
            Ok(())
        }
    }

    /// 请求给出的目录就是项目目录；没有给出时使用服务的工作目录。给出的
    /// 目录必须存在。
    fn directory(&self, directory: Option<&Path>) -> Result<PathBuf, PluginError> {
        let directory = directory
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.config.working_dir.clone());
        if directory.is_dir() {
            Ok(directory)
        } else {
            Err(PluginError::Invalid(
                "directory".to_owned(),
                "the project directory does not exist".to_owned(),
            ))
        }
    }

    async fn layers(&self, directory: &Path) -> Result<EnabledLayers, PluginError> {
        match &self.settings {
            Some(settings) => settings.enabled(directory).await,
            None => Ok(EnabledLayers::assume_enabled()),
        }
    }

    /// 在设置里记录一个插件的启用状态。配置模块没有挂载时不做任何事。
    async fn record_enabled(
        &self,
        scope: PluginScope,
        directory: &Path,
        id: &str,
        enabled: Option<bool>,
    ) -> Result<(), PluginError> {
        match &self.settings {
            Some(settings) => settings.set_enabled(scope, directory, id, enabled).await,
            None => Ok(()),
        }
    }

    /// 一个市场来源是否符合设置里的白名单和黑名单。配置模块没有挂载时不检查。
    async fn check_policy(
        &self,
        source: &MarketplaceSource,
        directory: &Path,
    ) -> Result<(), PluginError> {
        match &self.settings {
            Some(settings) => settings
                .policy(directory)
                .await?
                .check(source)
                .map_err(PluginError::PermissionDenied),
            None => Ok(()),
        }
    }

    /// 把请求里的插件标识解析成 `名称@市场`。纯名称在 `directory` 里可见的
    /// 已安装插件中查找，结果唯一时才成功。
    fn resolve_id<'a>(
        records: &'a InstalledRecords,
        plugin_id: &'a str,
        directory: &Path,
    ) -> Result<&'a str, PluginError> {
        let trimmed = plugin_id.trim();
        if split_plugin_id(trimmed).is_some() {
            return records
                .entries(trimmed)
                .iter()
                .any(|entry| is_visible(entry, directory))
                .then_some(trimmed)
                .ok_or_else(|| PluginError::NotFound(trimmed.to_owned()));
        }
        let candidates: Vec<&str> = records
            .iter()
            .filter(|(id, _)| {
                split_plugin_id(id).is_some_and(|(name, _)| name == trimmed)
                    && records
                        .entries(id)
                        .iter()
                        .any(|entry| is_visible(entry, directory))
            })
            .map(|(id, _)| id.as_str())
            .collect();
        match candidates.as_slice() {
            [only] => Ok(only),
            [] => Err(PluginError::NotFound(trimmed.to_owned())),
            _ => Err(PluginError::Invalid(
                "pluginId".to_owned(),
                format!(
                    "several installed plugins are named \"{trimmed}\" ({}); use name@marketplace",
                    candidates.join(", ")
                ),
            )),
        }
    }

    /// 读取一个已登记市场的清单。
    fn read_marketplace(
        registry: &MarketplaceRegistry,
        name: &str,
    ) -> Result<MarketplaceManifest, PluginError> {
        let record = registry
            .marketplaces
            .get(name)
            .ok_or_else(|| PluginError::NotFound(format!("marketplace {name}")))?;
        marketplace::read_marketplace(&record.install_location).map_err(|error| {
            PluginError::Invalid(
                MARKETPLACE_FILE.to_owned(),
                format!("the cached marketplace cannot be read: {error}"),
            )
        })
    }

    /// 在市场里找到一个插件的条目。
    fn find_entry<'a>(
        manifest: &'a MarketplaceManifest,
        marketplace: &str,
        name: &str,
    ) -> Result<&'a MarketplacePluginEntry, PluginError> {
        manifest
            .plugins
            .iter()
            .find(|entry| entry.name == name)
            .ok_or_else(|| {
                PluginError::NotFound(format!("plugin {name} in marketplace {marketplace}"))
            })
    }

    /// 找到安装请求对应的插件条目。标识写成 `名称@市场` 时以它为准；只写名称
    /// 时到 `marketplace` 里找，没有指定市场就在全部已登记的市场里查找，只有
    /// 唯一匹配时才成功。
    fn locate_entry(
        registry: &MarketplaceRegistry,
        plugin_id: &str,
        marketplace: Option<&str>,
    ) -> Result<(String, MarketplacePluginEntry), PluginError> {
        if let Some((name, market)) = split_plugin_id(plugin_id) {
            let manifest = Self::read_marketplace(registry, market)?;
            let entry = Self::find_entry(&manifest, market, name)?.clone();
            return Ok((market.to_owned(), entry));
        }
        let name = plugin_id.trim();
        validate_name(name)
            .map_err(|reason| PluginError::Invalid("pluginId".to_owned(), reason))?;
        if let Some(market) = marketplace {
            let manifest = Self::read_marketplace(registry, market)?;
            let entry = Self::find_entry(&manifest, market, name)?.clone();
            return Ok((market.to_owned(), entry));
        }
        let mut found = Vec::new();
        for (market, record) in &registry.marketplaces {
            let Ok(manifest) = marketplace::read_marketplace(&record.install_location) else {
                continue;
            };
            if let Some(entry) = manifest.plugins.iter().find(|entry| entry.name == name) {
                found.push((market.clone(), entry.clone()));
            }
        }
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => Err(PluginError::NotFound(format!(
                "plugin {name} in the registered marketplaces"
            ))),
            _ => Err(PluginError::Invalid(
                "pluginId".to_owned(),
                format!(
                    "several marketplaces provide a plugin named \"{name}\" ({}); set marketplaceId",
                    found
                        .iter()
                        .map(|(market, _)| market.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )),
        }
    }

    /// 一个插件的依赖声明，以插件自己的清单为准；清单读不出来时退回市场
    /// 条目里的声明。
    fn dependencies_of(
        registry: &MarketplaceRegistry,
        market: &str,
        entry: &MarketplacePluginEntry,
    ) -> Result<Vec<PluginDependency>, PluginError> {
        let record = registry
            .marketplaces
            .get(market)
            .ok_or_else(|| PluginError::NotFound(format!("marketplace {market}")))?;
        let source = record
            .install_location
            .join(marketplace::local_plugin_path(entry)?);
        Ok(manifest::read_plugin_manifest(&source)
            .map(|manifest| manifest.dependencies)
            .unwrap_or_else(|_| entry.dependencies.clone()))
    }

    /// 计算一次安装要写入缓存的插件及其顺序：依赖排在被依赖的插件之前。
    /// 已经安装并启用的依赖不再安装；出现循环依赖、依赖缺失或者跨市场的依赖
    /// 没有得到市场的允许时返回错误。
    #[allow(clippy::too_many_arguments)]
    fn visit(
        registry: &MarketplaceRegistry,
        market: &str,
        entry: &MarketplacePluginEntry,
        is_dependency: bool,
        enabled: &BTreeMap<String, bool>,
        stack: &mut Vec<String>,
        plan: &mut Vec<(String, MarketplacePluginEntry)>,
    ) -> Result<(), PluginError> {
        let id = plugin_id(&entry.name, market);
        if plan
            .iter()
            .any(|(known_market, known)| plugin_id(&known.name, known_market) == id)
        {
            return Ok(());
        }
        if is_dependency && enabled.get(&id) == Some(&true) {
            return Ok(());
        }
        if let Some(position) = stack.iter().position(|known| *known == id) {
            let mut cycle = stack[position..].to_vec();
            cycle.push(id);
            return Err(PluginError::Conflict(format!(
                "circular plugin dependency: {}",
                cycle.join(" -> ")
            )));
        }
        stack.push(id.clone());
        let own_manifest = Self::read_marketplace(registry, market)?;
        for dependency in &Self::dependencies_of(registry, market, entry)? {
            let target = dependency.marketplace().unwrap_or(market);
            if target != market
                && !own_manifest
                    .allow_cross_marketplace_dependencies_on
                    .iter()
                    .any(|allowed| allowed == target)
            {
                return Err(PluginError::PermissionDenied(format!(
                    "plugin {} depends on {}@{target}, and marketplace {market} does not allow dependencies on {target}",
                    plugin_id(&entry.name, market),
                    dependency.name()
                )));
            }
            let target_manifest = Self::read_marketplace(registry, target)?;
            let target_entry = Self::find_entry(&target_manifest, target, dependency.name())?;
            Self::visit(registry, target, target_entry, true, enabled, stack, plan)?;
        }
        stack.pop();
        plan.push((market.to_owned(), entry.clone()));
        Ok(())
    }

    /// 整理缓存：不再被任何安装使用的版本目录被做上孤儿标记，标记超过保留期
    /// 的目录被删除。
    fn sweep(&self, records: &InstalledRecords) {
        let in_use: Vec<PathBuf> = records
            .iter()
            .flat_map(|(_, entries)| entries)
            .map(|entry| normalize_path(&entry.install_path))
            .collect();
        let removed = install::sweep_orphans(&self.config.plugin_cache_dir(), |path| {
            in_use.contains(&normalize_path(path))
        });
        if !removed.is_empty() {
            agent_telemetry::event!(Debug, "orphaned plugin versions removed");
            tracing::debug!(count = removed.len(), "orphaned plugin versions removed");
        }
    }

    /// 按当前的记录和启用状态，重新登记插件携带的技能、命令、子代理和 MCP
    /// 服务器。
    pub async fn reconcile(&self) {
        if self.retired.load(Ordering::Acquire) {
            return;
        }
        self.reconcile_reported().await;
    }

    /// 重新读取安装记录和启用状态，并像 [`Self::reconcile`] 一样重新登记插件
    /// 携带的组件，然后按 `scope` 汇报结果。
    ///
    /// 刷新成功的是已启用、并且清单和组件都能读取的安装；已启用的安装读不出
    /// 清单或组件时计为失败。被禁用的插件不参与统计。登记本身总是处理全部
    /// 安装，`scope` 只决定统计哪些。
    ///
    /// # Errors
    ///
    /// 这个目录已经退役时返回 [`PluginError::Unavailable`]。
    pub async fn reload(&self, scope: ReloadScope) -> Result<PluginReloaded, PluginError> {
        self.ensure_active()?;
        let reconciled = self.reconcile_reported().await;
        let includes = |install: PluginScope| match scope {
            ReloadScope::All => true,
            ReloadScope::User => install == PluginScope::User,
            // 项目级的安装有两处：项目目录和项目本地目录。
            ReloadScope::Project => install.belongs_to_project(),
        };
        let mut result = PluginReloaded::default();
        for install in reconciled.refreshed {
            if includes(install) {
                result.refreshed = result.refreshed.saturating_add(1);
            }
        }
        for (id, install, reason) in reconciled.failures {
            if includes(install) {
                result.failed = result.failed.saturating_add(1);
                result.errors.push(format!("{id}: {reason}"));
            }
        }
        let mut pending = self
            .pending_extension_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for failure in std::mem::take(&mut *pending) {
            if includes(PluginScope::parse(&failure.scope).unwrap_or(PluginScope::User)) {
                result.extension_failed = result.extension_failed.saturating_add(1);
                result.extension_errors.push(extension_error(&failure));
            }
        }
        Ok(result)
    }

    /// [`Self::reconcile`] 的主体，返回本次重新登记时各个安装的情况。
    async fn reconcile_reported(&self) -> Reconciled {
        let _serial = self.reconciling.lock().await;
        let mut reconciled = Reconciled::default();
        let mut records = InstalledRecords::load(&self.config.installed_file()).value;
        if records.retain(|_, entry| entry.install_path.is_dir()) {
            let _ = records.save(&self.config.installed_file());
        }
        self.sweep(&records);

        let mut layers: BTreeMap<PathBuf, EnabledLayers> = BTreeMap::new();
        let mut instances = Vec::new();
        for (id, entries) in records.iter() {
            for entry in entries {
                let directory = match &entry.project_path {
                    Some(project) => project.clone(),
                    None => self.config.working_dir.clone(),
                };
                // 与列表接口使用同一套读取规则：清单和组件都读得出来才算加载
                // 成功，原因与列表里显示的一致。
                let loaded = load_installed(&self.config, id, entry);
                let Some(manifest) = loaded.manifest else {
                    reconciled
                        .failures
                        .push((id.clone(), entry.scope, loaded.errors.join("; ")));
                    continue;
                };
                if !layers.contains_key(&directory) {
                    let state = self.layers(&directory).await.unwrap_or_default();
                    layers.insert(directory.clone(), state);
                }
                if !layers[&directory].is_enabled(id) {
                    continue;
                }
                let (_, marketplace) = split_plugin_id(id).unwrap_or(("", ""));
                instances.push(Arc::new(PluginInstance {
                    id: id.clone(),
                    version: normalize_version(&entry.version)
                        .or_else(|_| {
                            manifest
                                .version
                                .as_deref()
                                .and_then(|version| normalize_version(version).ok())
                                .ok_or_else(|| "no version".to_owned())
                        })
                        .unwrap_or_else(|_| "0.0.0".to_owned()),
                    marketplace: marketplace.to_owned(),
                    scope: entry.scope,
                    root: entry.install_path.clone(),
                    project: entry
                        .scope
                        .belongs_to_project()
                        .then(|| normalize_path(&directory)),
                    manifest,
                }));
                if loaded.errors.is_empty() {
                    reconciled.refreshed.push(entry.scope);
                } else {
                    reconciled
                        .failures
                        .push((id.clone(), entry.scope, loaded.errors.join("; ")));
                }
            }
        }
        // Inline plugins belong to this process and never enter the installation records.
        for root in &self.inline_dirs {
            let root = self.config.working_dir.join(root);
            match manifest::read_plugin_manifest(&root) {
                Ok(manifest) => instances.push(Arc::new(PluginInstance {
                    id: plugin_id(&manifest.name, "inline"),
                    version: manifest
                        .version
                        .as_deref()
                        .and_then(|version| normalize_version(version).ok())
                        .unwrap_or_else(|| "0.0.0".to_owned()),
                    marketplace: "inline".into(),
                    scope: PluginScope::User,
                    root,
                    project: None,
                    manifest,
                })),
                Err(_) => {
                    agent_telemetry::event!(Warn, "an inline plugin manifest could not be loaded");
                    tracing::warn!("an inline plugin manifest could not be loaded")
                }
            }
        }
        if let Ok(mut registrations) = self.registrations.lock() {
            *registrations = self.catalogs.register(&instances, &self.config.working_dir);
        }
        self.reconcile_mcp(&instances).await;
        *self
            .instance_cache
            .write()
            .unwrap_or_else(|error| error.into_inner()) = instances.clone();
        let _ = self.reconcile_extensions_locked(&instances).await;
        self.reconcile_hooks(&instances).await;
        reconciled
    }

    /// 让扩展集合与 `instances` 一致。调用方必须已经持有 `reconciling` 锁。
    async fn reconcile_extensions_locked(
        &self,
        instances: &[Arc<PluginInstance>],
    ) -> Option<PluginExtensionReport> {
        let Some(report) = self.catalogs.reconcile_extensions(instances).await else {
            // 扩展服务还没有发布，或者已经随 sidecar 退役；下一次设置变化或重载
            // 会再试一次。
            return None;
        };
        for failure in &report.failures {
            agent_telemetry::event!(Warn, "plugin extension reconcile failed");
            tracing::warn!(
                target: "codeagent_extension_sidecar",
                {
                    "plugin.id" = %failure.plugin_id,
                    "plugin.name" = %failure.plugin,
                    "plugin.version" = %failure.version,
                    "plugin.marketplace" = %failure.marketplace,
                    "plugin.scope" = %failure.scope,
                    "extension.file" = %failure.file,
                    stage = failure.stage.as_str(),
                    reason = %failure.reason,
                },
                "plugin extension reconcile failed"
            );
        }
        if !report.failures.is_empty() {
            let mut pending = self
                .pending_extension_failures
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            // 同一个失败可能在多次 reconcile 里重复出现；重载只汇报一次。
            for failure in &report.failures {
                if !pending.contains(failure) {
                    pending.push(failure.clone());
                }
            }
        }
        *self
            .last_extension_report
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(report);
        self.last_extension_report()
    }

    /// 用缓存的已启用实例重新对齐扩展。sidecar 登记扩展服务时调用这条路径，
    /// 不重复登记技能、命令、子代理和 MCP 服务器。
    pub async fn reconcile_extensions_from_cache(&self) -> Option<PluginExtensionReport> {
        // 先取 reconciling 锁再读缓存：并发的完整 reconcile 可能正在更新缓存，先读
        // 会用旧实例列表把新状态改回去。
        let _serial = self.reconciling.lock().await;
        let instances = self
            .instance_cache
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        self.reconcile_extensions_locked(&instances).await
    }

    /// 登记 sidecar 发布的扩展服务：写入晚绑定句柄，再用缓存的已启用实例对齐
    /// 扩展。只走扩展路径，不重复登记技能、命令、子代理和 MCP 服务器。
    pub async fn register_extension_service(
        &self,
        service: Arc<plugin_management_contracts::PluginExtensionService>,
    ) {
        if self.retired.load(Ordering::Acquire) {
            return;
        }
        *self.catalogs.extension_handle().write().await = Some(service);
        if let Some(report) = self.reconcile_extensions_from_cache().await {
            agent_telemetry::event!(
                Info,
                "plugin extensions reconciled after the sidecar registered",
            );
            tracing::info!(
                target: "codeagent_extension_sidecar",
                registered = report.registered,
                removed = report.removed,
                skipped = report.skipped,
                failures = report.failures.len(),
                "plugin extensions reconciled after the sidecar registered"
            );
        }
    }

    /// 让扩展集合与 `instances` 一致。`retire` 用空列表清理全部插件扩展。
    pub async fn reconcile_extensions(&self, instances: &[Arc<PluginInstance>]) {
        let _serial = self.reconciling.lock().await;
        let _ = self.reconcile_extensions_locked(instances).await;
    }

    /// 最近一次扩展处理的结果。
    pub fn last_extension_report(&self) -> Option<PluginExtensionReport> {
        self.last_extension_report
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// 最近一次 reconcile 得到的已启用插件实例数。
    pub fn enabled_plugin_count(&self) -> usize {
        self.instance_cache
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }

    /// 让 MCP 模块里的插件服务器与已启用的插件保持一致：不再需要的服务器被
    /// 移除，新出现或者配置变了的服务器重新登记。移除失败的服务器留在登记
    /// 里，下一次重新登记时再试。
    async fn reconcile_mcp(&self, instances: &[Arc<PluginInstance>]) {
        let Some(mcp) = &self.catalogs.mcp else {
            return;
        };
        let mut wanted: Vec<WantedMcp> = Vec::new();
        for instance in instances {
            let declarations = McpDeclarations::load(&instance.root, &instance.manifest);
            let directories = PluginDirectories::of(&self.config, instance);
            for server in declarations.names() {
                wanted.push(WantedMcp {
                    id: instance.id.clone(),
                    plugin: instance.manifest.name.clone(),
                    server: server.to_owned(),
                    declarations: declarations.clone(),
                    directories: directories.clone(),
                });
            }
        }
        let mut registered = match self.registered_mcp.lock() {
            Ok(registered) => registered.clone(),
            Err(_) => return,
        };
        let stale: Vec<(String, RegisteredMcp)> = registered
            .iter()
            .filter(|(name, current)| {
                wanted.iter().all(|server| {
                    server.name() != name.as_str()
                        || server.id != current.id
                        || !matches!(
                            server.declarations.transport(&server.server, &server.directories),
                            Ok((transport, tool_overrides)) if transport == current.transport && tool_overrides == current.tool_overrides
                        )
                })
            })
            .map(|(name, current)| (name.clone(), current.clone()))
            .collect();
        for (name, current) in stale {
            match crate::mcp::unregister(mcp, &name).await {
                Ok(()) => {
                    registered.remove(&name);
                }
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "an MCP server of a plugin cannot be removed from the MCP client",
                    );
                    tracing::warn!(
                        plugin = %current.id,
                        server = %current.server,
                        reason = %error,
                        "an MCP server of a plugin cannot be removed from the MCP client"
                    )
                }
            }
        }
        for server in wanted {
            let name = server.name();
            if registered.contains_key(&name) {
                continue;
            }
            let (transport, tool_overrides) = match server
                .declarations
                .transport(&server.server, &server.directories)
            {
                Ok(configuration) => configuration,
                Err(reason) => {
                    agent_telemetry::event!(
                        Warn,
                        "an MCP server of a plugin is not registered because its configuration is invalid",
                    );
                    tracing::warn!(
                        plugin = server.id,
                        server = server.server,
                        reason = %reason,
                        "an MCP server of a plugin is not registered because its configuration is invalid"
                    );
                    continue;
                }
            };
            // 数据目录在第一次使用时创建，服务器可以往里面保存数据。
            let _ = std::fs::create_dir_all(&server.directories.data);
            match crate::mcp::register(mcp, &name, transport.clone(), tool_overrides.clone()).await
            {
                // 连接失败不在这里报告：它的状态由 MCP 模块提供给客户端。
                Ok(_) => {
                    registered.insert(
                        name,
                        RegisteredMcp {
                            id: server.id.to_owned(),
                            plugin: server.plugin.to_owned(),
                            server: server.server.to_owned(),
                            transport,
                            tool_overrides,
                        },
                    );
                }
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "an MCP server of a plugin cannot be registered with the MCP client",
                    );
                    tracing::warn!(
                        plugin = server.id,
                        server = server.server,
                        reason = %error,
                        "an MCP server of a plugin cannot be registered with the MCP client"
                    )
                }
            }
        }
        if let Ok(mut guard) = self.registered_mcp.lock() {
            *guard = registered;
        }
    }

    /// 撤销这个目录：移除它登记的 MCP 服务器，注销它登记的全部来源，之后拒绝
    /// 所有操作。
    pub async fn retire(&self) {
        // 先清理插件扩展：sidecar 仍在运行，可以发送 `plugin/unload`。个别卸载失败
        // 只记录日志，不阻止其余组件退役。
        self.reconcile_extensions(&[]).await;
        self.retired.store(true, Ordering::Release);
        *self.catalogs.extension_handle().write().await = None;
        let registered: Vec<(String, RegisteredMcp)> = match self.registered_mcp.lock() {
            Ok(registered) => registered
                .iter()
                .map(|(name, current)| (name.clone(), current.clone()))
                .collect(),
            // 锁被破坏时没有可移除的服务器。
            Err(_) => Vec::new(),
        };
        if let Some(mcp) = &self.catalogs.mcp {
            for (name, current) in &registered {
                if let Err(error) = crate::mcp::unregister(mcp, name).await {
                    agent_telemetry::event!(
                        Warn,
                        "an MCP server of a plugin cannot be removed while retiring",
                    );
                    tracing::warn!(
                        plugin = %current.id,
                        server = %current.server,
                        reason = %error,
                        "an MCP server of a plugin cannot be removed while retiring"
                    );
                }
            }
        }
        if let Ok(mut registered) = self.registered_mcp.lock() {
            registered.clear();
        }
        if let Ok(mut registrations) = self.registrations.lock() {
            *registrations = Registrations::default();
        }
        if let Some(hooks) = &self.hook_service {
            for _ in 0..3 {
                if hooks.0.retire_plugin_owner(&self.hook_owner_lease).is_ok() {
                    break;
                }
            }
        }
        if let Ok(mut owned) = self.owned_hooks.lock() {
            owned.clear();
        }
    }

    async fn list_plugins(
        &self,
        directory: Option<&Path>,
        filter: &PluginListFilter,
    ) -> Result<Vec<InstalledPlugin>, PluginError> {
        self.ensure_active()?;
        let directory = self.directory(directory)?;
        let records = InstalledRecords::load(&self.config.installed_file()).value;
        let layers = self.layers(&directory).await?;
        let mut items = Vec::new();
        for (id, _) in records.iter() {
            let Some(entry) = effective_entry(&records, id, None, &directory) else {
                continue;
            };
            items.push(item(
                id,
                entry,
                &load_installed(&self.config, id, entry),
                &layers,
            ));
        }
        for name in builtin::BUILTIN_LSP_PLUGINS {
            items.push(builtin::builtin_plugin(
                name,
                layers.is_enabled_unless_default_off(&plugin_id(name, BUILTIN_MARKETPLACE)),
            ));
        }
        Ok(items
            .into_iter()
            .filter(|item| matches(item, filter))
            .collect())
    }

    async fn detail(
        &self,
        plugin_id: &str,
        scope: Option<PluginScope>,
        directory: Option<&Path>,
    ) -> Result<PluginDetail, PluginError> {
        self.ensure_active()?;
        let directory = self.directory(directory)?;
        let layers = self.layers(&directory).await?;
        if let Some(name) = builtin_name(plugin_id) {
            let installed = builtin::builtin_plugin(
                name,
                layers.is_enabled_unless_default_off(plugin_id.trim()),
            );
            return Ok(PluginDetail {
                installed,
                description: Some(
                    "A language server plugin that ships with the product. Enabling it takes \
effect when the language server runtime is available."
                        .to_owned(),
                ),
                author: None,
                git_commit_sha: None,
                components: PluginComponents::default(),
            });
        }
        if scope == Some(PluginScope::Managed) {
            return Err(PluginError::Invalid(
                "scope".to_owned(),
                "only builtin plugins use the managed scope".to_owned(),
            ));
        }
        let records = InstalledRecords::load(&self.config.installed_file()).value;
        let id = Self::resolve_id(&records, plugin_id, &directory)?;
        let entry = effective_entry(&records, id, scope, &directory)
            .ok_or_else(|| PluginError::NotFound(id.to_owned()))?;
        let loaded = load_installed(&self.config, id, entry);
        let installed = item(id, entry, &loaded, &layers);
        Ok(PluginDetail {
            description: loaded
                .manifest
                .as_ref()
                .and_then(|manifest| manifest.description.clone()),
            author: loaded
                .manifest
                .as_ref()
                .and_then(|manifest| manifest.author.clone()),
            git_commit_sha: entry.git_commit_sha.clone(),
            components: loaded.components,
            installed,
        })
    }

    async fn install_plugin(&self, request: &InstallRequest) -> Result<InstallReport, PluginError> {
        self.ensure_active()?;
        if !request.scope.is_installable() {
            return Err(PluginError::Invalid(
                "scope".to_owned(),
                format!(
                    "{} is not a scope plugins can be installed to",
                    request.scope.as_str()
                ),
            ));
        }
        let directory = self.directory(request.directory.as_deref())?;
        let scope = request.scope;
        let _serial = self.mutation.lock().await;
        let registry = MarketplaceRegistry::load(&self.config.marketplaces_file()).value;
        let mut records = InstalledRecords::load(&self.config.installed_file()).value;

        let (root_market, root_entry) = Self::locate_entry(
            &registry,
            &request.plugin_id,
            request.marketplace.as_deref(),
        )?;
        let root_id = plugin_id(&root_entry.name, &root_market);
        let record = registry
            .marketplaces
            .get(&root_market)
            .ok_or_else(|| PluginError::NotFound(format!("marketplace {root_market}")))?;
        self.check_policy(&record.source, &directory).await?;
        if let Some(version) = &request.version {
            let wanted = normalize_version(version)
                .map_err(|reason| PluginError::Invalid("version".to_owned(), reason))?;
            // 市场条目声明了版本时，只能安装那个版本。
            if let Some(available) = root_entry
                .version
                .as_ref()
                .filter(|available| **available != wanted)
            {
                return Err(PluginError::Invalid(
                    "version".to_owned(),
                    format!("only version {available} is available from this marketplace"),
                ));
            }
        }

        // 已经启用的依赖不再重复安装。
        let layers = self.layers(&directory).await?;
        let enabled: BTreeMap<String, bool> = records
            .iter()
            .filter_map(|(id, _)| {
                effective_entry(&records, id, Some(scope), &directory)?;
                Some((id.clone(), layers.is_enabled(id)))
            })
            .collect();
        let mut plan = Vec::new();
        Self::visit(
            &registry,
            &root_market,
            &root_entry,
            false,
            &enabled,
            &mut Vec::new(),
            &mut plan,
        )?;

        let timestamp = now();
        let mut report = None;
        for (market, entry) in plan {
            let Some(record) = registry.marketplaces.get(&market) else {
                return Err(PluginError::NotFound(format!("marketplace {market}")));
            };
            let source = record
                .install_location
                .join(marketplace::local_plugin_path(&entry)?);
            if !source.is_dir() {
                return Err(PluginError::Invalid(
                    "source".to_owned(),
                    format!("the source of plugin \"{}\" is not on disk", entry.name),
                ));
            }
            let manifest = manifest::read_plugin_manifest(&source)?;
            if manifest.name != entry.name {
                return Err(PluginError::Invalid(
                    marketplace::MARKETPLACE_MANIFEST.to_owned(),
                    format!(
                        "the plugin at the source of \"{}\" is named \"{}\"",
                        entry.name, manifest.name
                    ),
                ));
            }
            let version = entry
                .version
                .clone()
                .or(manifest.version.clone())
                .unwrap_or_else(|| "0.0.0".to_owned());
            let id = plugin_id(&entry.name, &market);
            let destination = self.config.version_dir(&market, &entry.name, &version);
            install::stage_tree(&source, &destination)?;
            install::clear_orphan_marker(&destination)?;

            let existing = records
                .entries(&id)
                .iter()
                .find(|known| known.scope == scope && is_visible(known, &directory));
            let previous_version = existing.map(|known| known.version.clone());
            let installed_at =
                existing.map_or_else(|| timestamp.clone(), |known| known.installed_at.clone());
            records.upsert(
                &id,
                InstallEntry {
                    scope,
                    install_path: destination.clone(),
                    version: version.clone(),
                    installed_at,
                    last_updated: timestamp.clone(),
                    git_commit_sha: None,
                    project_path: scope
                        .belongs_to_project()
                        .then(|| normalize_path(&directory)),
                },
            );
            self.record_enabled(scope, &directory, &id, Some(true))
                .await?;
            if id == root_id {
                report = Some(InstallReport {
                    id,
                    version,
                    scope,
                    install_path: destination,
                    previous_version,
                });
            }
        }
        records.save(&self.config.installed_file())?;
        self.sweep(&records);
        self.reconcile().await;
        report.ok_or_else(|| {
            PluginError::Unavailable("the installation produced no report".to_owned())
        })
    }

    async fn remove_plugin(&self, request: &RemoveRequest) -> Result<RemoveReport, PluginError> {
        self.ensure_active()?;
        if builtin_name(&request.plugin_id).is_some() {
            return Err(PluginError::Unsupported(
                "builtin plugins cannot be uninstalled".to_owned(),
            ));
        }
        if request.scope == Some(PluginScope::Managed) {
            return Err(PluginError::Invalid(
                "scope".to_owned(),
                "only builtin plugins use the managed scope".to_owned(),
            ));
        }
        let directory = self.directory(request.directory.as_deref())?;
        let _serial = self.mutation.lock().await;
        let mut records = InstalledRecords::load(&self.config.installed_file()).value;
        let id = Self::resolve_id(&records, &request.plugin_id, &directory)?.to_owned();
        let Some(entry) = effective_entry(&records, &id, request.scope, &directory).cloned() else {
            return Err(PluginError::NotFound(format!(
                "{id} at {}",
                request.scope.map_or("any scope", PluginScope::as_str)
            )));
        };
        let Some(removed) = records.remove(&id, entry.scope, entry.project_path.as_deref()) else {
            return Err(PluginError::Unavailable(format!(
                "{id} could not be removed from the installation records"
            )));
        };
        self.record_enabled(removed.scope, &directory, &id, None)
            .await?;
        // 同一个版本的目录可能还被其他范围或者其他项目的安装使用。
        let still_used = records
            .entries(&id)
            .iter()
            .any(|known| same_path(&known.install_path, &removed.install_path));
        let removed_path = if still_used {
            None
        } else {
            install::mark_orphan(&removed.install_path)?;
            Some(removed.install_path)
        };
        if !request.keep_data && records.entries(&id).is_empty() {
            let (name, market) = split_plugin_id(&id).unwrap_or((id.as_str(), ""));
            let _ = install::remove_tree(&self.config.data_dir(market, name));
        }
        records.save(&self.config.installed_file())?;
        self.reconcile().await;
        Ok(RemoveReport {
            id,
            scope: removed.scope,
            removed_path,
            kept_data: request.keep_data,
        })
    }

    /// 依赖 `id` 并且处于启用状态的已安装插件。
    fn reverse_dependents(
        &self,
        id: &str,
        records: &InstalledRecords,
        directory: &Path,
        layers: &EnabledLayers,
    ) -> Vec<String> {
        let Some((name, market)) = split_plugin_id(id) else {
            return Vec::new();
        };
        let mut dependents = Vec::new();
        for (other, _) in records.iter() {
            if other == id || !layers.is_enabled(other) {
                continue;
            }
            let Some(entry) = effective_entry(records, other, None, directory) else {
                continue;
            };
            let Ok(manifest) = manifest::read_plugin_manifest(&entry.install_path) else {
                continue;
            };
            let owner = split_plugin_id(other).map(|(_, owner)| owner);
            let depends = manifest.dependencies.iter().any(|dependency| {
                if dependency.name() != name {
                    return false;
                }
                match dependency.marketplace() {
                    Some(declared) => declared == market,
                    // 依赖没有写市场时，表示与声明依赖的插件在同一个市场。
                    None => owner == Some(market),
                }
            });
            if depends {
                dependents.push(other.clone());
            }
        }
        dependents
    }

    async fn set_enabled_plugin(
        &self,
        request: &SetEnabledRequest,
    ) -> Result<EnabledReport, PluginError> {
        self.ensure_active()?;
        let directory = self.directory(request.directory.as_deref())?;
        let _serial = self.mutation.lock().await;
        let records = InstalledRecords::load(&self.config.installed_file()).value;
        let (id, scope) = match builtin_name(&request.plugin_id) {
            // 内置插件不经过安装，启用状态记录在用户级的设置里。
            Some(_) => (request.plugin_id.trim().to_owned(), PluginScope::User),
            None => {
                let id = Self::resolve_id(&records, &request.plugin_id, &directory)?.to_owned();
                let entry = effective_entry(&records, &id, None, &directory)
                    .ok_or_else(|| PluginError::NotFound(id.clone()))?;
                (id, entry.scope)
            }
        };
        if self.settings.is_none() {
            return Err(PluginError::Unsupported(
                "the configuration service is not mounted, so plugins cannot be enabled or disabled"
                    .to_owned(),
            ));
        }
        self.record_enabled(scope, &directory, &id, Some(request.enabled))
            .await?;
        let layers = self.layers(&directory).await?;
        // 反向依赖用来提醒用户：禁用之后，哪些已启用的插件会失去依赖。启用时
        // 不需要提醒。
        let reverse_dependents = if request.enabled {
            Vec::new()
        } else {
            self.reverse_dependents(&id, &records, &directory, &layers)
        };
        self.reconcile().await;
        Ok(EnabledReport {
            id,
            scope,
            enabled: request.enabled,
            reverse_dependents,
        })
    }

    fn marketplaces(&self) -> Result<Vec<MarketplaceSummary>, PluginError> {
        self.ensure_active()?;
        let registry = MarketplaceRegistry::load(&self.config.marketplaces_file()).value;
        Ok(registry
            .marketplaces
            .iter()
            .map(|(name, record)| summary(name, record))
            .collect())
    }

    fn marketplace(&self, name: &str) -> Result<MarketplaceDetail, PluginError> {
        self.ensure_active()?;
        let registry = MarketplaceRegistry::load(&self.config.marketplaces_file()).value;
        let record = registry
            .marketplaces
            .get(name)
            .ok_or_else(|| PluginError::NotFound(format!("marketplace {name}")))?;
        let manifest = Self::read_marketplace(&registry, name)?;
        Ok(MarketplaceDetail {
            name: manifest.name,
            owner: manifest.owner,
            description: manifest.description,
            version: manifest.version,
            auto_update: record.auto_update,
            last_updated: record.last_updated.clone(),
            plugins: manifest.plugins,
        })
    }

    fn marketplace_plugin(
        &self,
        marketplace: &str,
        plugin: &str,
    ) -> Result<MarketplacePlugin, PluginError> {
        self.ensure_active()?;
        let registry = MarketplaceRegistry::load(&self.config.marketplaces_file()).value;
        let manifest = Self::read_marketplace(&registry, marketplace)?;
        let entry = Self::find_entry(&manifest, marketplace, plugin)?.clone();
        Ok(MarketplacePlugin {
            marketplace: marketplace.to_owned(),
            entry,
        })
    }

    async fn add_marketplace(
        &self,
        request: &AddMarketplaceRequest,
    ) -> Result<AddedMarketplace, PluginError> {
        self.ensure_active()?;
        let directory = self.directory(request.directory.as_deref())?;
        let _serial = self.mutation.lock().await;
        let source = marketplace::resolve_marketplace_source(&request.source, Some(&directory))?;
        let source_record = record_source(&source);
        self.check_policy(&source_record, &directory).await?;
        let manifest = source.read()?;
        let name = manifest.name.clone();
        let mut registry = MarketplaceRegistry::load(&self.config.marketplaces_file()).value;
        let destination = self.config.marketplace_dir(&name);
        let (auto_update, already_materialized) = match registry.marketplaces.get(&name) {
            Some(existing) if existing.source != source_record => {
                return Err(PluginError::Conflict(format!(
                    "marketplace {name} is already registered from another source; remove it before adding it again"
                )));
            }
            Some(existing) => {
                let unchanged = marketplace::read_marketplace(&existing.install_location)
                    .is_ok_and(|cached| cached == manifest);
                (existing.auto_update, unchanged)
            }
            None => (false, false),
        };
        if !already_materialized {
            install::stage_tree(source.root(), &destination)?;
        }
        registry.marketplaces.insert(
            name.clone(),
            MarketplaceRecord {
                auto_update,
                last_updated: Some(now()),
                install_location: destination,
                source: source_record,
            },
        );
        registry.save(&self.config.marketplaces_file())?;
        Ok(AddedMarketplace {
            name,
            already_materialized,
        })
    }

    async fn remove_marketplace(&self, name: &str) -> Result<RemovedMarketplace, PluginError> {
        self.ensure_active()?;
        let _serial = self.mutation.lock().await;
        let mut registry = MarketplaceRegistry::load(&self.config.marketplaces_file()).value;
        let record = registry
            .marketplaces
            .remove(name)
            .ok_or_else(|| PluginError::NotFound(format!("marketplace {name}")))?;
        let mut records = InstalledRecords::load(&self.config.installed_file()).value;
        let mut removed_plugins = Vec::new();
        let installed: Vec<String> = records
            .iter()
            .filter(|(id, _)| split_plugin_id(id).is_some_and(|(_, market)| market == name))
            .map(|(id, _)| id.clone())
            .collect();
        for id in installed {
            for entry in records.entries(&id).to_vec() {
                let directory = entry
                    .project_path
                    .clone()
                    .unwrap_or_else(|| self.config.working_dir.clone());
                let _ = self
                    .record_enabled(entry.scope, &directory, &id, None)
                    .await;
                let _ = records.remove(&id, entry.scope, entry.project_path.as_deref());
            }
            removed_plugins.push(id);
        }
        records.save(&self.config.installed_file())?;
        registry.save(&self.config.marketplaces_file())?;
        install::remove_tree(&record.install_location)?;
        // 插件的源码目录不再被引用，由整理缓存的步骤做上孤儿标记。
        self.sweep(&records);
        self.reconcile().await;
        Ok(RemovedMarketplace {
            name: name.to_owned(),
            removed_plugins,
        })
    }

    async fn refresh_marketplace(&self, name: &str) -> Result<MarketplaceSummary, PluginError> {
        self.ensure_active()?;
        let _serial = self.mutation.lock().await;
        let mut registry = MarketplaceRegistry::load(&self.config.marketplaces_file()).value;
        let Some(mut record) = registry.marketplaces.get(name).cloned() else {
            return Err(PluginError::NotFound(format!("marketplace {name}")));
        };
        let Some(path) = record.source.path.as_deref() else {
            return Err(PluginError::Unsupported(
                "this marketplace cannot be refreshed because its source is not local".to_owned(),
            ));
        };
        let origin = Path::new(path);
        if marketplace::read_marketplace(origin).is_err() {
            return Err(PluginError::Invalid(
                "source".to_owned(),
                "the marketplace is no longer available at its source".to_owned(),
            ));
        }
        install::stage_tree(origin, &record.install_location)?;
        record.last_updated = Some(now());
        registry
            .marketplaces
            .insert(name.to_owned(), record.clone());
        registry.save(&self.config.marketplaces_file())?;
        Ok(summary(name, &record))
    }

    async fn set_auto_update(&self, name: &str, auto_update: bool) -> Result<(), PluginError> {
        self.ensure_active()?;
        let _serial = self.mutation.lock().await;
        let mut registry = MarketplaceRegistry::load(&self.config.marketplaces_file()).value;
        let Some(record) = registry.marketplaces.get_mut(name) else {
            return Err(PluginError::NotFound(format!("marketplace {name}")));
        };
        record.auto_update = auto_update;
        registry.save(&self.config.marketplaces_file())
    }
}

const MARKETPLACE_FILE: &str = marketplace::MARKETPLACE_MANIFEST;

/// 指向插件目录的共享句柄，插件管理的服务经由它发布。插件的适配器另外保留
/// 一份 `Arc`：配置变化时用它重新登记来源，退役时用它注销来源。
pub struct SharedPluginCatalog(pub Arc<PluginCatalog>);

impl PluginManagementBackend for SharedPluginCatalog {
    fn register_extension_service<'a>(
        &'a self,
        service: Arc<plugin_management_contracts::PluginExtensionService>,
    ) -> PluginFuture<'a, ()> {
        Box::pin(async move {
            self.0.register_extension_service(service).await;
            Ok(())
        })
    }

    fn list<'a>(
        &'a self,
        directory: Option<&'a Path>,
        filter: &'a PluginListFilter,
    ) -> PluginFuture<'a, Vec<InstalledPlugin>> {
        Box::pin(async move { self.0.list_plugins(directory, filter).await })
    }

    fn detail<'a>(
        &'a self,
        plugin_id: &'a str,
        scope: Option<PluginScope>,
        directory: Option<&'a Path>,
    ) -> PluginFuture<'a, PluginDetail> {
        Box::pin(async move { self.0.detail(plugin_id, scope, directory).await })
    }

    fn install<'a>(&'a self, request: &'a InstallRequest) -> PluginFuture<'a, InstallReport> {
        Box::pin(async move { self.0.install_plugin(request).await })
    }

    fn remove<'a>(&'a self, request: &'a RemoveRequest) -> PluginFuture<'a, RemoveReport> {
        Box::pin(async move { self.0.remove_plugin(request).await })
    }

    fn set_enabled<'a>(
        &'a self,
        request: &'a SetEnabledRequest,
    ) -> PluginFuture<'a, EnabledReport> {
        Box::pin(async move { self.0.set_enabled_plugin(request).await })
    }

    fn marketplaces(&self) -> PluginFuture<'_, Vec<MarketplaceSummary>> {
        Box::pin(async move { self.0.marketplaces() })
    }

    fn marketplace<'a>(&'a self, name: &'a str) -> PluginFuture<'a, MarketplaceDetail> {
        Box::pin(async move { self.0.marketplace(name) })
    }

    fn marketplace_plugin<'a>(
        &'a self,
        marketplace: &'a str,
        plugin: &'a str,
    ) -> PluginFuture<'a, MarketplacePlugin> {
        Box::pin(async move { self.0.marketplace_plugin(marketplace, plugin) })
    }

    fn add_marketplace<'a>(
        &'a self,
        request: &'a AddMarketplaceRequest,
    ) -> PluginFuture<'a, AddedMarketplace> {
        Box::pin(async move { self.0.add_marketplace(request).await })
    }

    fn remove_marketplace<'a>(&'a self, name: &'a str) -> PluginFuture<'a, RemovedMarketplace> {
        Box::pin(async move { self.0.remove_marketplace(name).await })
    }

    fn refresh_marketplace<'a>(&'a self, name: &'a str) -> PluginFuture<'a, MarketplaceSummary> {
        Box::pin(async move { self.0.refresh_marketplace(name).await })
    }

    fn set_marketplace_auto_update<'a>(
        &'a self,
        name: &'a str,
        auto_update: bool,
    ) -> PluginFuture<'a, ()> {
        Box::pin(async move { self.0.set_auto_update(name, auto_update).await })
    }
}
