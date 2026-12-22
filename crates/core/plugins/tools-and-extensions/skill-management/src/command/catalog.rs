//! 命令注册表及其内置的文件系统 Provider。
//!
//! Provider 负责发现；注册表负责合并顺序和查找。
//! 其他插件可以通过
//! [`CommandCatalog::register_provider`] / `skill_command_contracts::CommandCatalogService::register_provider` 接入新来源。

use codeagent_extension_assets::{
    AssetError, CommandFields, CompatFlags, CompatKind, DEFAULT_MAX_FILE_BYTES, display_path,
    parse_command_fields, placeholder_hints, read_frontmatter_file, read_text_file,
    validate_command_name,
};
use skill_command_contracts::{CommandCatalogBackend, ExtensionProviderId};
use skill_command_contracts::{
    CommandDefinition, CommandEdits, CommandProvider, CommandSummary, CompatSource, ExtensionError,
    ExtensionScope, HookCommand, PluginScope, RunContext, SourceScan, plan_command_edits,
};
use skill_command_contracts::{FrontmatterHookRegistry, FrontmatterKind, frontmatter_hooks_of};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

/// 环境变量：扩展配置目录。其下的 `commands` 子目录是一个来源，优先级介于
/// 项目级和用户级之间。
pub const ADDITIONAL_ASSETS_DIR: &str = "CODEAGENT3_ADDITIONAL_ASSETS_DIR";

#[derive(Clone, Debug)]
/// 命令目录的配置：到哪里找命令文件，以及单个文件的大小上限。
pub struct CommandConfig {
    /// 用户级命令目录，例如 `~/.cac/commands`。
    pub user_root: PathBuf,
    /// 没有给出工作目录时使用的项目级命令目录。
    pub project_root: PathBuf,
    /// 没有给出工作目录时使用的项目本地命令目录；为空路径时不扫描。
    pub local_root: PathBuf,
    /// 扩展配置目录下的命令目录；没有配置时为 `None`。
    pub additional_root: Option<PathBuf>,
    /// 单个命令文件允许的最大字节数；超过的文件被忽略。
    pub max_file_bytes: usize,
}

impl CommandConfig {
    /// 按宿主数据目录和进程工作目录得到默认配置。
    pub fn for_data_dir(data_dir: &Path, cwd: &Path) -> Self {
        Self {
            user_root: data_dir.join("commands"),
            project_root: cwd.join(".cac").join("commands"),
            local_root: cwd.join(".cac").join("local").join("commands"),
            additional_root: additional_root(data_dir),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    /// 按进程的工作目录得到默认配置，用户级目录取自用户主目录。
    pub fn for_cwd(cwd: &Path) -> Self {
        Self::for_data_dir(&home_dir().join(".cac"), cwd)
    }

    /// 当前工作目录无法解析时，使用宿主数据目录并停用项目级来源。
    pub fn without_project_root_for_data_dir(data_dir: &Path) -> Self {
        Self {
            additional_root: additional_root(data_dir),
            ..Self::new(data_dir.join("commands"), "")
        }
    }

    /// 当前工作目录无法解析时的配置：保留用户级目录，停用项目级来源。
    ///
    /// 项目级目录指向一个不存在的路径，扫描时会得到空列表而不是错误，
    /// 因此用户级命令照常可用，其余服务也不必因为一个目录而无法启动。
    pub fn without_project_root() -> Self {
        Self::without_project_root_for_data_dir(&home_dir().join(".cac"))
    }

    /// `project_root` 是一个现成的命令目录。给出工作目录的请求会改为扫描
    /// `<工作目录>/.cac/commands`；这种配置下没有项目本地的来源。
    pub fn new(user_root: impl Into<PathBuf>, project_root: impl Into<PathBuf>) -> Self {
        Self {
            user_root: user_root.into(),
            project_root: project_root.into(),
            local_root: PathBuf::new(),
            additional_root: None,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

/// 扩展配置目录下的命令目录，来自环境变量 [`ADDITIONAL_ASSETS_DIR`]。
pub fn additional_root(data_dir: &Path) -> Option<PathBuf> {
    crate::env_access::ENVIRONMENT
        .var_os(ADDITIONAL_ASSETS_DIR)
        .map(PathBuf::from)
        .and_then(|directory| {
            codeagent_extension_assets::distinct_additional_assets_dir(&directory, data_dir)
        })
        .map(|directory| directory.join("commands"))
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[derive(Clone, Debug)]
struct LoadedCommand {
    name: String,
    description: String,
    scope: ExtensionScope,
    path: String,
    content: String,
    directory: PathBuf,
    /// 资产在磁盘上的原生路径，仅供删除使用。
    ///
    /// `path` 是展示字符串，目录分隔符已被统一成正斜杠；在 Unix 上反斜杠
    /// 可以是文件名的一部分，所以不能拿 `path` 当文件路径用。
    native_path: PathBuf,
    fields: CommandFields,
}

/// 面向单个来源的内置目录 Provider。它在每次查询时重新扫描，
/// 因此文件变化无需重新加载即可看到；目录足够小，这样做的开销可以忽略。
/// 每个 scope 挂载一个 Provider；重名由注册表裁决，
/// 因此这个 Provider 不需要知道其他 Provider 的存在。
pub struct FileSystemCommandProvider {
    /// 没有给出工作目录时扫描的目录。
    root: PathBuf,
    scope: ExtensionScope,
    max_file_bytes: usize,
    /// 随工作目录变化的来源：扫描 `<工作目录>/<relative>`。
    relative: Option<PathBuf>,
    /// 项目级来源从工作目录逐级向上，直到仓库根目录。
    upward: bool,
}

impl FileSystemCommandProvider {
    /// 创建一个读取 `root` 目录的命令来源；`scope` 决定它在同名裁决中
    /// 的优先级。
    pub fn new(root: impl Into<PathBuf>, scope: ExtensionScope, max_file_bytes: usize) -> Self {
        Self {
            root: root.into(),
            scope,
            max_file_bytes,
            relative: None,
            upward: false,
        }
    }

    /// 创建读取用户级目录的命令来源。
    pub fn user(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::User, DEFAULT_MAX_FILE_BYTES)
    }

    /// 扩展配置目录下的来源。
    pub fn additional(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::Additional, DEFAULT_MAX_FILE_BYTES)
    }

    /// 项目级来源。没有给出工作目录时扫描 `default_root`；给出时从工作目录
    /// 开始逐级向上，加载每一层的 `.cac/commands`，离工作目录近的一层优先。
    pub fn project(default_root: impl Into<PathBuf>) -> Self {
        Self {
            relative: Some(PathBuf::from(".cac").join("commands")),
            upward: true,
            ..Self::new(
                default_root,
                ExtensionScope::Project,
                DEFAULT_MAX_FILE_BYTES,
            )
        }
    }

    /// 项目本地的来源：`<工作目录>/.cac/local/commands`，不提交到版本库。
    /// 没有给出工作目录时扫描 `default_root`；为空路径时没有这一层。
    pub fn local(default_root: impl Into<PathBuf>) -> Self {
        Self {
            relative: Some(PathBuf::from(".cac").join("local").join("commands")),
            upward: false,
            ..Self::new(default_root, ExtensionScope::Local, DEFAULT_MAX_FILE_BYTES)
        }
    }

    fn scan(&self, directory: Option<&Path>) -> Vec<LoadedCommand> {
        self.scan_reporting(directory).0
    }

    /// 扫描这个来源，连同没能加载的候选文件一起返回。
    fn scan_reporting(&self, directory: Option<&Path>) -> Scan {
        let Some(relative) = &self.relative else {
            return scan_root(&self.root, self.scope, self.max_file_bytes);
        };
        let default_directory = self
            .root
            .parent()
            .and_then(Path::parent)
            .filter(|_| self.root.ends_with(".cac/commands"));
        let roots = match (directory, self.upward, default_directory) {
            (Some(start), true, _) | (None, true, Some(start)) => {
                codeagent_extension_assets::discover_native_project_dirs(
                    start,
                    default_directory,
                    "commands",
                )
            }
            (Some(start), false, _) => vec![start.join(relative)],
            (None, _, _) => vec![self.root.clone()],
        };
        let mut commands = Vec::new();
        let mut seen = BTreeSet::new();
        let mut skipped = Vec::new();
        for root in roots
            .into_iter()
            .filter(|root| !root.as_os_str().is_empty())
        {
            let (found, failed) = scan_root(&root, self.scope, self.max_file_bytes);
            skipped.extend(failed);
            commands.extend(
                found
                    .into_iter()
                    .filter(|command| seen.insert(command.name.clone())),
            );
        }
        (commands, skipped)
    }

    fn summary(command: &LoadedCommand) -> CommandSummary {
        CommandSummary {
            name: command.name.clone(),
            description: command.description.clone(),
            scope: command.scope,
            path: command.path.clone(),
            fields: command.fields.clone(),
        }
    }

    fn loaded_definition(command: LoadedCommand) -> CommandDefinition {
        CommandDefinition {
            summary: Self::summary(&command),
            content: command.content,
            directory: command.directory,
        }
    }
}

impl CommandProvider for FileSystemCommandProvider {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(self.scan(None).iter().map(Self::summary).collect())
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(self.scan(directory).iter().map(Self::summary).collect())
    }

    /// 一次扫描就得到了每个文件的正文，直接连同摘要一起返回，不再逐条重扫。
    fn definitions_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<CommandDefinition>, ExtensionError> {
        Ok(self
            .scan(directory)
            .into_iter()
            .map(Self::loaded_definition)
            .collect())
    }

    fn rescan_at(&self, directory: Option<&Path>) -> Result<SourceScan, ExtensionError> {
        let (commands, skipped) = self.scan_reporting(directory);
        Ok(SourceScan {
            found: commands.into_iter().map(|command| command.name).collect(),
            skipped,
        })
    }

    /// 删除时使用发现阶段记录的原生路径。命令都是单个 `.md` 文件。
    fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        self.remove_at(name, None)
    }

    fn remove_at(&self, name: &str, directory: Option<&Path>) -> Result<bool, ExtensionError> {
        // Discovery may include the main checkout. Never delete its inherited files.
        let root = match (directory, &self.relative) {
            (Some(directory), Some(relative)) => directory.join(relative),
            _ => self.root.clone(),
        };
        let command = scan_root(&root, self.scope, self.max_file_bytes)
            .0
            .into_iter()
            .find(|command| command.name == name)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))?;
        match std::fs::remove_file(&command.native_path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(ExtensionError::Unavailable(error.kind().to_string())),
        }
    }

    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        self.get_at(name, None)
    }

    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        self.scan(directory)
            .into_iter()
            .find(|command| command.name == name)
            .map(Self::loaded_definition)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn scope(&self) -> ExtensionScope {
        self.scope
    }
}

struct CompatCommandProvider {
    default_directory: PathBuf,
    kind: CompatKind,
    source: CompatSource,
    flags: Arc<CompatFlags>,
    max_file_bytes: usize,
}

impl CompatCommandProvider {
    fn scan(&self, directory: Option<&Path>) -> Vec<LoadedCommand> {
        if !self.flags.enabled(self.kind) {
            return Vec::new();
        }
        let cwd = directory.unwrap_or(&self.default_directory);
        let config_dir = match self.kind {
            CompatKind::OpenCode => ".opencode",
            CompatKind::Claude => ".claude",
            CompatKind::Agents => ".agents",
        };
        let mut roots = codeagent_extension_assets::discover_compat_dirs(
            cwd,
            Some(&self.default_directory),
            config_dir,
            "commands",
        );
        let opencode_config_dir = (self.kind == CompatKind::OpenCode)
            .then(|| crate::env_access::ENVIRONMENT.var_os("OPENCODE_CONFIG_DIR"))
            .flatten()
            .map(PathBuf::from);
        roots.extend(codeagent_extension_assets::discover_user_compat_dirs(
            self.kind,
            "commands",
            opencode_config_dir.as_deref(),
        ));
        let scope = ExtensionScope::Compat(self.source);
        let mut found = Vec::new();
        let mut names = BTreeSet::new();
        let mut files = BTreeSet::new();
        for root in roots {
            for mut command in
                scan_root_with_markdown_case(&root, scope, self.max_file_bytes, true).0
            {
                let identity = fs::canonicalize(&command.native_path)
                    .unwrap_or_else(|_| command.native_path.clone());
                if !files.insert(identity) {
                    continue;
                }
                if let Some(name) = compat_command_name(&root, &command.native_path) {
                    command.name = name;
                }
                if self.kind == CompatKind::OpenCode {
                    self.convert_opencode(&mut command);
                }
                if names.insert(command.name.clone()) {
                    found.push(command);
                }
            }
        }
        if self.kind == CompatKind::OpenCode {
            self.inline_commands(cwd, scope, &names, &mut found);
        }
        found
    }

    fn convert_opencode(&self, command: &mut LoadedCommand) {
        let Ok(frontmatter) = read_frontmatter_file(&command.native_path, self.max_file_bytes)
        else {
            return;
        };
        let model = frontmatter.text("model");
        let is_opencode = frontmatter.values.contains_key("subtask")
            || frontmatter.values.contains_key("variant")
            || model.is_some_and(|model| model.contains('/'))
            || (frontmatter.values.contains_key("agent")
                && !frontmatter.values.contains_key("context"));
        if !is_opencode {
            return;
        }
        command.content = codeagent_extension_assets::convert_argument_indices(&command.content);
        if let Some(model) = model {
            command.fields.policy.model = Some(strip_provider(model));
        }
        if frontmatter.text("agent").is_some()
            || matches!(
                frontmatter.values.get("subtask"),
                Some(serde_yaml::Value::Bool(true))
            )
        {
            command.fields.policy.context = RunContext::Fork;
        }
        if let Some(variant) = frontmatter.text("variant") {
            command.fields.policy.effort =
                codeagent_extension_assets::map_effort(variant).map(str::to_owned);
        }
    }

    fn inline_commands(
        &self,
        cwd: &Path,
        scope: ExtensionScope,
        names: &BTreeSet<String>,
        commands: &mut Vec<LoadedCommand>,
    ) {
        for (config_path, _) in codeagent_extension_assets::discover_opencode_config_files(
            cwd,
            Some(&self.default_directory),
            crate::env_access::ENVIRONMENT
                .var_os("OPENCODE_CONFIG_DIR")
                .map(PathBuf::from)
                .as_deref(),
        ) {
            let Ok(text) =
                codeagent_extension_assets::read_text_file(&config_path, self.max_file_bytes)
            else {
                continue;
            };
            let Ok(root) = codeagent_extension_assets::parse_jsonc(&text) else {
                continue;
            };
            let mut file_budget = self.max_file_bytes.min(DEFAULT_MAX_FILE_BYTES);
            for (name, value) in codeagent_extension_assets::object_record(&root, "command") {
                if names.contains(&name) || validate_command_name(&name).is_err() {
                    continue;
                }
                let Some(object) = value.as_object() else {
                    continue;
                };
                let Some(template) = object.get("template") else {
                    continue;
                };
                let Some(content) = inline_text(template, config_path.parent(), &mut file_budget)
                else {
                    continue;
                };
                let content = codeagent_extension_assets::convert_argument_indices(&content);
                if content.trim().is_empty() {
                    continue;
                }
                let mut fields = CommandFields::default();
                fields.policy.model = object
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .map(strip_provider);
                fields.policy.agent = object
                    .get("agent")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                if fields.policy.agent.is_some()
                    || object.get("subtask").and_then(serde_json::Value::as_bool) == Some(true)
                {
                    fields.policy.context = RunContext::Fork;
                }
                fields.policy.effort = object
                    .get("variant")
                    .and_then(serde_json::Value::as_str)
                    .and_then(codeagent_extension_assets::map_effort)
                    .map(str::to_owned);
                fields.hints = placeholder_hints(&content, &fields);
                let description = object
                    .get("description")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| first_line(&content));
                commands.push(LoadedCommand {
                    name: name.clone(),
                    description,
                    scope,
                    path: format!("{}#command.{name}", display_path(&config_path)),
                    content: content.trim().to_owned(),
                    directory: config_path
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_default(),
                    native_path: config_path.clone(),
                    fields,
                });
            }
        }
    }
}

impl CommandProvider for CompatCommandProvider {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(self
            .scan(None)
            .iter()
            .map(FileSystemCommandProvider::summary)
            .collect())
    }

    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        self.scan(None)
            .into_iter()
            .find(|command| command.name == name)
            .map(FileSystemCommandProvider::loaded_definition)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(self
            .scan(directory)
            .iter()
            .map(FileSystemCommandProvider::summary)
            .collect())
    }

    /// 一次扫描就得到了每个文件的正文，直接连同摘要一起返回，不再逐条重扫。
    fn definitions_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<CommandDefinition>, ExtensionError> {
        Ok(self
            .scan(directory)
            .into_iter()
            .map(FileSystemCommandProvider::loaded_definition)
            .collect())
    }

    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        self.scan(directory)
            .into_iter()
            .find(|command| command.name == name)
            .map(FileSystemCommandProvider::loaded_definition)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn scope(&self) -> ExtensionScope {
        ExtensionScope::Compat(self.source)
    }
}

struct RegisteredCommandProvider {
    id: ExtensionProviderId,
    provider: Arc<dyn CommandProvider>,
    scope: ExtensionScope,
    priority: u32,
}

/// 在锁内复制出来的一份 Provider 引用，按裁决顺序排列。
type ProviderRefs = Vec<(ExtensionProviderId, Arc<dyn CommandProvider>)>;

/// 合并的所有者。重名按 scope 裁决（取值大的 scope 胜出，见
/// [`ExtensionScope`]），再按 Provider 的 `priority()`，最后按注册顺序。
pub struct CommandCatalog {
    providers: Mutex<Vec<RegisteredCommandProvider>>,
    next_provider_id: AtomicU64,
    /// 这份目录所属的代次已经退役，不再允许它删除文件。
    ///
    /// 退役的目录仍可能被调用方持有的句柄引用。新一代的目录正在使用同一个
    /// 目录下的资产，旧句柄如果还能删除文件，就会把新目录正在使用的资产删掉。
    retired: AtomicBool,
    /// 钩子对命令清单的修改，见 `skill_command_contracts::command_hooks`。
    ///
    /// 修改按命令的名称记录，在每次列出和查找时应用，不改动任何文件。命令文件
    /// 增删改之后不需要重新收集：新的命令会照常出现，已有命令上的修改继续生效。
    edits: RwLock<CommandEdits>,
    /// 命令文件头里的钩子的登记表，见 `skill_command_contracts::frontmatter_hooks`。
    frontmatter_hooks: FrontmatterHookRegistry,
}

impl CommandCatalog {
    /// 创建一个还没有登记任何来源的空目录。
    pub fn new() -> Self {
        Self {
            providers: Mutex::new(Vec::new()),
            next_provider_id: AtomicU64::new(1),
            retired: AtomicBool::new(false),
            edits: RwLock::new(CommandEdits::default()),
            frontmatter_hooks: FrontmatterHookRegistry::new(),
        }
    }

    /// 命令文件头里的钩子的登记表。插件在激活时用它的 `set_hook_lookup` 提供查找
    /// 钩子服务的方式。
    pub fn frontmatter_hooks(&self) -> &FrontmatterHookRegistry {
        &self.frontmatter_hooks
    }

    /// 便捷构造函数：为每个来源挂载一个文件系统 Provider。
    pub fn load(config: &CommandConfig) -> Result<Self, ExtensionError> {
        Self::load_with_compat(config, Arc::new(CompatFlags::default()))
    }

    /// 为每个来源挂载一个文件系统 Provider，并让兼容来源共用 `compat_flags`
    /// 这份开关。插件用这个构造方法，命令目录与技能目录就随同一份设置一起
    /// 刷新兼容来源。
    pub fn load_with_compat(
        config: &CommandConfig,
        compat_flags: Arc<CompatFlags>,
    ) -> Result<Self, ExtensionError> {
        let catalog = Self::new();
        catalog.register_provider(Arc::new(FileSystemCommandProvider::user(&config.user_root)));
        catalog.register_provider(Arc::new(FileSystemCommandProvider::project(
            &config.project_root,
        )));
        // 项目本地的来源始终登记：没有默认目录时它只在请求给出工作目录后
        // 才有内容。
        catalog.register_provider(Arc::new(FileSystemCommandProvider::local(
            &config.local_root,
        )));
        if let Some(additional_root) = &config.additional_root {
            catalog.register_provider(Arc::new(FileSystemCommandProvider::additional(
                additional_root,
            )));
        }
        let default_directory = config
            .project_root
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        for (kind, source) in [
            (CompatKind::OpenCode, CompatSource::OpenCode),
            (CompatKind::Claude, CompatSource::Claude),
            (CompatKind::Agents, CompatSource::Agents),
        ] {
            catalog.register_provider(Arc::new(CompatCommandProvider {
                default_directory: default_directory.clone(),
                kind,
                source,
                flags: compat_flags.clone(),
                max_file_bytes: config.max_file_bytes,
            }));
        }
        Ok(catalog)
    }

    /// 登记一个命令来源，返回它的登记编号；用 [`Self::unregister_provider`]
    /// 和这个编号可以注销它。
    pub fn register_provider(&self, provider: Arc<dyn CommandProvider>) -> ExtensionProviderId {
        let id = self.next_provider_id.fetch_add(1, Ordering::Relaxed);
        let scope = provider.scope();
        let priority = provider.priority();
        if let Ok(mut providers) = self.providers.lock() {
            // 先按 scope 降序，再按 priority 降序，最后按 id 升序。
            let index = providers
                .iter()
                .position(|entry| (entry.scope, entry.priority) < (scope, priority))
                .unwrap_or(providers.len());
            providers.insert(
                index,
                RegisteredCommandProvider {
                    id,
                    provider,
                    scope,
                    priority,
                },
            );
        }
        id
    }

    /// 注销之前登记的命令来源。
    pub fn unregister_provider(&self, id: ExtensionProviderId) {
        // 在锁内只摘除注册项；摘下来的项要等锁释放后才销毁。注册项可能持有
        // Provider 的最后一个 `Arc`，而 Provider 的析构可能释放它在同一个目录里
        // 登记的另一条句柄，那会再次请求这把非重入的锁。
        let removed = if let Ok(mut providers) = self.providers.lock() {
            providers
                .extract_if(.., |entry| entry.id == id)
                .collect::<Vec<_>>()
        } else {
            return;
        };
        drop(removed);
    }

    /// 在锁内复制有序的 Provider 引用，返回后锁已释放。
    ///
    /// `list()` / `get()` 是外部 Provider 的回调：Provider 可能回过头来读取
    /// 同一个目录（例如先查一条基础命令再返回）。持有非重入的 `providers`
    /// 锁去调用回调，会让这类回调等待自己正持有的锁。所以回调一律在锁外执行。
    fn provider_snapshot(&self) -> Result<ProviderRefs, ExtensionError> {
        let providers = self
            .providers
            .lock()
            .map_err(|_| ExtensionError::Unavailable("command provider lock is poisoned".into()))?;
        Ok(providers
            .iter()
            .map(|entry| (entry.id, Arc::clone(&entry.provider)))
            .collect())
    }

    /// 各个来源的命令合并后的清单，不包含钩子的修改。
    fn merged(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
        let providers = self.provider_snapshot()?;
        let mut merged = BTreeMap::new();
        for (id, provider) in &providers {
            match provider.list_at(directory) {
                Ok(commands) => {
                    for command in commands {
                        merged.entry(command.name.clone()).or_insert(command);
                    }
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "command provider skipped");
                    tracing::warn!(provider_id = id, error = %error, "command provider skipped");
                }
            }
        }
        let mut commands: Vec<_> = merged.into_values().collect();
        commands.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(commands)
    }

    /// 各个来源的命令完整内容合并后的清单，不包含钩子的修改。合并的规则与
    /// [`Self::merged`] 相同：第一个声明某个名称的来源胜出。
    fn merged_definitions(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<CommandDefinition>, ExtensionError> {
        let providers = self.provider_snapshot()?;
        let mut merged = BTreeMap::new();
        for (id, provider) in &providers {
            match provider.definitions_at(directory) {
                Ok(commands) => {
                    for command in commands {
                        merged
                            .entry(command.summary.name.clone())
                            .or_insert(command);
                    }
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "command provider skipped");
                    tracing::warn!(provider_id = id, error = %error, "command provider skipped");
                }
            }
        }
        let mut commands: Vec<_> = merged.into_values().collect();
        commands.sort_by(|left, right| left.summary.name.cmp(&right.summary.name));
        Ok(commands)
    }

    fn snapshot(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
        let merged = self.merged(directory)?;
        let edits = self.command_edits()?;
        Ok(apply_edits(merged, &edits))
    }

    /// 当前生效的钩子修改。修改无法读取时按“没有修改”处理。
    fn command_edits(&self) -> Result<CommandEdits, ExtensionError> {
        self.edits
            .read()
            .map(|edits| edits.clone())
            .map_err(|_| ExtensionError::Unavailable("command edits lock is poisoned".into()))
    }

    /// 交给命令定义钩子的清单：各个来源的全部命令，带有正文。
    ///
    /// 清单里不包含钩子之前的修改，所以每次收集都从同一份原始清单出发，修改
    /// 不会层层叠加。读取正文需要访问各个来源，在阻塞线程池上调用。
    pub fn current_commands(&self) -> Result<Vec<HookCommand>, ExtensionError> {
        self.merged(None)?
            .into_iter()
            .map(|summary| {
                let prompt = self.raw_definition(&summary.name, None, None)?.content;
                Ok(HookCommand {
                    name: summary.name,
                    description: summary.description,
                    prompt,
                })
            })
            .collect()
    }

    /// 用命令定义钩子返回的清单更新修改，替换之前的修改。
    ///
    /// 规则见 `skill_command_contracts::command_hooks::plan_command_edits`。
    pub fn apply_command_edits(&self, edits: CommandEdits) {
        if let Ok(mut current) = self.edits.write() {
            *current = edits;
        }
    }

    /// 收集一次命令定义钩子的修改并应用：把现有的清单交给钩子，用返回的清单
    /// 计算修改。
    pub fn apply_hook_definitions(&self, returned: &[HookCommand]) -> Result<(), ExtensionError> {
        let current = self.current_commands()?;
        self.apply_command_edits(plan_command_edits(&current, returned));
        Ok(())
    }

    /// 从各个来源查找一个命令，不包含钩子新增的命令。
    fn raw_definition(
        &self,
        name: &str,
        scope: Option<ExtensionScope>,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        let providers = self.provider_snapshot()?;
        for (_, provider) in &providers {
            if scope.is_some_and(|scope| scope != provider.scope()) {
                continue;
            }
            match provider.get_at(name, directory) {
                Ok(definition) => return Ok(definition),
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }

    fn definition(
        &self,
        name: &str,
        scope: Option<ExtensionScope>,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        let edits = self.command_edits()?;
        // 被钩子删除的命令不再存在，也不能通过其他名称找到它所在的文件。
        if edits.removed.contains(name) {
            return Err(ExtensionError::NotFound(name.to_owned()));
        }
        match self.raw_definition(name, scope, directory) {
            Ok(mut definition) => {
                if let Some(description) = edits.descriptions.get(name) {
                    definition.summary.description = description.clone();
                }
                Ok(definition)
            }
            // 各个来源都没有这个名称时再看钩子新增的命令：与现有命令同名时
            // 现有命令优先，所以它排在各个来源之后。
            Err(ExtensionError::NotFound(_)) => {
                let wanted = scope.unwrap_or(HOOK_COMMAND_SCOPE);
                if wanted != HOOK_COMMAND_SCOPE {
                    return Err(ExtensionError::NotFound(name.to_owned()));
                }
                edits
                    .added
                    .iter()
                    .find(|command| command.name == name)
                    .map(added_definition)
                    .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
            }
            Err(error) => Err(error),
        }
    }
}

/// 钩子新增的命令所属的来源。它们由钩子在运行时提供，不对应任何文件，归入
/// 插件携带的命令：与它们一样不能通过管理接口删除。
const HOOK_COMMAND_SCOPE: ExtensionScope = ExtensionScope::Plugin(PluginScope::Local);

/// 把钩子的修改应用到合并后的清单上。
fn apply_edits(mut commands: Vec<CommandSummary>, edits: &CommandEdits) -> Vec<CommandSummary> {
    commands.retain(|command| !edits.removed.contains(&command.name));
    for command in &mut commands {
        if let Some(description) = edits.descriptions.get(&command.name) {
            command.description = description.clone();
        }
    }
    for added in &edits.added {
        // 与现有命令同名的新增不生效：现有的命令优先。
        if commands.iter().any(|command| command.name == added.name) {
            continue;
        }
        commands.push(added_summary(added));
    }
    commands.sort_by(|left, right| left.name.cmp(&right.name));
    commands
}

/// 把钩子的修改应用到合并后的完整清单上，规则与 [`apply_edits`] 相同。
/// 钩子不能改写已有命令的正文，所以这里只涉及描述、删除和新增。
fn apply_edits_to_definitions(
    mut commands: Vec<CommandDefinition>,
    edits: &CommandEdits,
) -> Vec<CommandDefinition> {
    commands.retain(|command| !edits.removed.contains(&command.summary.name));
    for command in &mut commands {
        if let Some(description) = edits.descriptions.get(&command.summary.name) {
            command.summary.description = description.clone();
        }
    }
    for added in &edits.added {
        // 与现有命令同名的新增不生效：现有的命令优先。
        if commands
            .iter()
            .any(|command| command.summary.name == added.name)
        {
            continue;
        }
        commands.push(added_definition(added));
    }
    commands.sort_by(|left, right| left.summary.name.cmp(&right.summary.name));
    commands
}

/// 钩子新增的一条命令的摘要。没有给出描述时，与命令文件一样取正文的第一行。
fn added_summary(command: &HookCommand) -> CommandSummary {
    let mut fields = CommandFields::default();
    fields.hints = placeholder_hints(&command.prompt, &fields);
    let description = if command.description.is_empty() {
        first_line(&command.prompt)
    } else {
        command.description.clone()
    };
    CommandSummary {
        name: command.name.clone(),
        description,
        scope: HOOK_COMMAND_SCOPE,
        path: format!("hook:{}", command.name),
        fields,
    }
}

/// 钩子新增的一条命令。它不在任何目录里，内置变量指向空目录。
fn added_definition(command: &HookCommand) -> CommandDefinition {
    CommandDefinition {
        summary: added_summary(command),
        content: command.prompt.trim().to_owned(),
        directory: PathBuf::new(),
    }
}

impl Default for CommandCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandCatalogBackend for CommandCatalog {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        self.snapshot(None)
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
        self.snapshot(directory)
    }

    /// 与 [`Self::list_at`] 相同的清单和顺序，每一项连同它的正文。各个来源
    /// 都用自己的 `definitions_at`，文件只扫描一遍。
    fn definitions_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<CommandDefinition>, ExtensionError> {
        let merged = self.merged_definitions(directory)?;
        let edits = self.command_edits()?;
        Ok(apply_edits_to_definitions(merged, &edits))
    }

    /// 与列出时一样按来源的顺序合并：第一个声明某个名称的来源胜出，名称只
    /// 计一次。某个来源读不出来时记为一条失败，其余来源照常统计。
    fn rescan_at(
        &self,
        scopes: &[ExtensionScope],
        directory: Option<&Path>,
    ) -> Result<SourceScan, ExtensionError> {
        let providers = self.provider_snapshot()?;
        let mut merged = BTreeSet::new();
        let mut skipped = Vec::new();
        for (id, provider) in &providers {
            if !scopes.contains(&provider.scope()) {
                continue;
            }
            match provider.rescan_at(directory) {
                Ok(scan) => {
                    merged.extend(scan.found);
                    skipped.extend(scan.skipped);
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "command provider skipped");
                    tracing::warn!(provider_id = id, error = %error, "command provider skipped");
                    skipped.push((format!("{} source", provider.scope()), error.to_string()));
                }
            }
        }
        Ok(SourceScan {
            found: merged.into_iter().collect(),
            skipped,
        })
    }

    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        self.definition(name, None, None)
    }

    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        self.definition(name, None, directory)
    }

    fn load(&self, name: &str) -> Result<String, ExtensionError> {
        Ok(self.definition(name, None, None)?.content)
    }

    /// 加载之后，把命令文件头里的钩子登记到会话上。登记失败不影响加载。
    fn load_for_session(
        &self,
        name: &str,
        caller: skill_command_contracts::Caller,
        directory: Option<&Path>,
        session_id: Option<&str>,
    ) -> Result<CommandDefinition, ExtensionError> {
        let definition = self.load_for(name, caller, directory)?;
        if let Some(session_id) = session_id
            && let Some(hooks) = frontmatter_hooks_of(
                FrontmatterKind::Command,
                &definition.summary.name,
                definition.summary.scope,
                &definition.directory,
                &definition.summary.fields.policy.hooks,
            )
        {
            self.frontmatter_hooks.register(&hooks, session_id);
        }
        Ok(definition)
    }

    fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        self.remove_at(name, None, None)
    }

    fn remove_at(
        &self,
        name: &str,
        scope: Option<ExtensionScope>,
        directory: Option<&Path>,
    ) -> Result<bool, ExtensionError> {
        // 由插件、内置或外部工具维护的来源不能删除：删除会改动别人维护的文件。
        if let Some(scope) = scope.filter(|scope| !scope.is_removable()) {
            return Err(ExtensionError::Unsupported(format!(
                "assets from {} cannot be removed",
                scope.as_str()
            )));
        }
        // 退役的目录不再删除文件：它的句柄可能仍被调用方持有，而新一代的目录
        // 正在使用同一个目录下的资产，旧句柄删掉它们会让新目录的资产消失。
        if self.retired.load(Ordering::SeqCst) {
            return Err(ExtensionError::Unavailable(
                "command catalogue is retired".to_owned(),
            ));
        }
        // 被钩子删除的命令不再存在。不能借着删除它，把磁盘上同名的文件删掉。
        if self.command_edits()?.removed.contains(name) {
            return Err(ExtensionError::NotFound(name.to_owned()));
        }
        // 先确定是哪个 Provider 提供了这个命令，再让同一个 Provider 删除：
        // 只有它持有资产的原生路径。
        let providers = self.provider_snapshot()?;
        for (_, provider) in &providers {
            if scope.is_some_and(|scope| scope != provider.scope()) {
                continue;
            }
            match provider.get_at(name, directory) {
                Ok(_) => return provider.remove_at(name, directory),
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }

    fn retire(&self) {
        self.retired.store(true, Ordering::SeqCst);
    }

    fn register_provider(&self, provider: Arc<dyn CommandProvider>) -> ExtensionProviderId {
        CommandCatalog::register_provider(self, provider)
    }

    fn unregister_provider(&self, id: ExtensionProviderId) {
        CommandCatalog::unregister_provider(self, id);
    }
}

/// 扫描一个来源得到的结果：加载成功的命令，以及没能加载的候选文件。
type Scan = (Vec<LoadedCommand>, Vec<(String, String)>);

fn scan_root(
    root: &Path,
    scope: ExtensionScope,
    max_file_bytes: usize,
) -> (Vec<LoadedCommand>, Vec<(String, String)>) {
    scan_root_with_markdown_case(root, scope, max_file_bytes, false)
}

fn scan_root_with_markdown_case(
    root: &Path,
    scope: ExtensionScope,
    max_file_bytes: usize,
    case_insensitive_markdown: bool,
) -> (Vec<LoadedCommand>, Vec<(String, String)>) {
    let mut commands = Vec::new();
    let mut skipped = Vec::new();
    walk(
        root,
        root,
        scope,
        max_file_bytes,
        case_insensitive_markdown,
        0,
        &mut commands,
        &mut skipped,
    );
    (commands, skipped)
}

/// 扫描一个目录及其子目录，`root` 下每个 `.md` 文件是一条命令。没能加载的
/// 候选文件记入 `skipped`：名称是命令的名称，另附原因。
fn walk(
    root: &Path,
    directory: &Path,
    scope: ExtensionScope,
    max_file_bytes: usize,
    case_insensitive_markdown: bool,
    depth: usize,
    commands: &mut Vec<LoadedCommand>,
    skipped: &mut Vec<(String, String)>,
) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    for path in paths {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                // 不记录完整路径：它包含用户主目录或项目位置。作用域加上文件名
                // 足以定位是哪一项出了问题。
                agent_telemetry::event!(Warn, "command entry skipped");
                tracing::warn!(
                    scope = %scope,
                    entry = ?path.file_name().and_then(|name| name.to_str()),
                    error = %error,
                    "command entry skipped"
                );
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            walk(
                root,
                &path,
                scope,
                max_file_bytes,
                case_insensitive_markdown,
                depth + 1,
                commands,
                skipped,
            );
            continue;
        }
        let is_markdown = path.extension().is_some_and(|extension| {
            extension == "md" || (case_insensitive_markdown && extension.eq_ignore_ascii_case("md"))
        });
        if !metadata.is_file() || !is_markdown {
            continue;
        }
        let name = if case_insensitive_markdown {
            compat_command_name(root, &path)
        } else {
            command_name(root, &path)
        };
        let Some(name) = name else {
            continue;
        };
        if validate_command_name(&name).is_err() {
            continue;
        }
        match load_command(&path, &name, scope, max_file_bytes) {
            Ok(command) => commands.push(command),
            Err(error) => {
                agent_telemetry::event!(Warn, "command skipped");
                tracing::warn!(
                    scope = %scope,
                    name = %name,
                    reason = error.reason(),
                    "command skipped"
                );
                skipped.push((name, error.reason().to_owned()));
            }
        }
    }
}

fn command_name(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return None;
        };
        let text = part.to_str()?.trim();
        if text.is_empty() || text == "." || text == ".." {
            return None;
        }
        parts.push(text.to_owned());
    }
    let last = parts.pop()?;
    let stem = last.strip_suffix(".md").unwrap_or(&last);
    if stem.is_empty() {
        return None;
    }
    parts.push(stem.to_owned());
    Some(parts.join(":"))
}

fn compat_command_name(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => part.to_str().map(str::to_owned),
            _ => None,
        })
        .collect();
    let file = parts.pop()?;
    let base = if file.eq_ignore_ascii_case("SKILL.md") {
        parts.pop()?
    } else {
        Path::new(&file).file_stem()?.to_str()?.to_owned()
    };
    parts.push(base);
    Some(parts.join(":"))
}

fn strip_provider(model: &str) -> String {
    model
        .split_once('/')
        .map_or_else(|| model.to_owned(), |(_, model)| model.to_owned())
}

fn inline_text(
    value: &serde_json::Value,
    base: Option<&Path>,
    file_budget: &mut usize,
) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Object(object) => {
            let path = object.get("file")?.as_str()?;
            let path = Path::new(path);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                base?.join(path)
            };
            if *file_budget == 0 {
                return None;
            }
            let content = read_text_file(&path, *file_budget).ok()?;
            *file_budget -= content.len();
            Some(content)
        }
        _ => None,
    }
}

fn load_command(
    path: &Path,
    name: &str,
    scope: ExtensionScope,
    max_file_bytes: usize,
) -> Result<LoadedCommand, AssetError> {
    let frontmatter = read_frontmatter_file(path, max_file_bytes)?;
    let content = frontmatter.body.trim().to_owned();
    if content.is_empty() {
        return Err(AssetError::MissingFrontmatter);
    }
    let description = frontmatter
        .text("description")
        .map(str::to_owned)
        .unwrap_or_else(|| first_line(&content))
        .chars()
        .take(500)
        .collect();
    let (mut fields, report) = parse_command_fields(&frontmatter);
    // 自动补全的参数提示取决于正文中的占位符，所以在加载时推导一次。
    fields.hints = placeholder_hints(&frontmatter.body, &fields);
    for issue in &report.issues {
        agent_telemetry::event!(Warn, "command field ignored");
        tracing::warn!(
            scope = %scope,
            name = %name,
            field = %issue.field,
            line = issue.line,
            "command field ignored"
        );
    }
    Ok(LoadedCommand {
        name: name.to_owned(),
        description,
        scope,
        path: display_path(path),
        content,
        directory: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        native_path: path.to_path_buf(),
        fields,
    })
}

fn first_line(content: &str) -> String {
    content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('#').trim().to_owned())
        .unwrap_or_default()
}
