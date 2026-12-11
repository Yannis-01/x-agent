//! 命令注册表及其内置的文件系统 Provider。
//!
//! Provider 负责发现；注册表负责合并顺序和查找。
//! 其他插件可以通过
//! [`CommandCatalog::register_provider`] / `skill_command_contracts::CommandCatalogService::register_provider` 接入新来源。

use codeagent_extension_assets::{
    AssetError, CommandFields, DEFAULT_MAX_FILE_BYTES, display_path, parse_command_fields,
    placeholder_hints, read_frontmatter_file, validate_command_name,
};
use skill_command_contracts::{CommandCatalogBackend, ExtensionProviderId};
use skill_command_contracts::{
    CommandDefinition, CommandProvider, CommandSummary, ExtensionError, ExtensionScope, SourceScan,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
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
    /// 按进程的工作目录得到默认配置，用户级目录取自用户主目录。
    pub fn for_cwd(cwd: &Path) -> Self {
        Self {
            user_root: home_dir().join(".cac").join("commands"),
            project_root: cwd.join(".cac").join("commands"),
            local_root: cwd.join(".cac").join("local").join("commands"),
            additional_root: additional_root(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    /// 当前工作目录无法解析时的配置：保留用户级目录，停用项目级来源。
    ///
    /// 项目级目录指向一个不存在的路径，扫描时会得到空列表而不是错误，
    /// 因此用户级命令照常可用，其余服务也不必因为一个目录而无法启动。
    pub fn without_project_root() -> Self {
        Self::new(home_dir().join(".cac").join("commands"), "")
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
pub fn additional_root() -> Option<PathBuf> {
    std::env::var_os(ADDITIONAL_ASSETS_DIR)
        .map(PathBuf::from)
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
        let Some(start) = directory else {
            if self.root.as_os_str().is_empty() {
                return (Vec::new(), Vec::new());
            }
            return scan_root(&self.root, self.scope, self.max_file_bytes);
        };
        let mut commands = Vec::new();
        let mut seen = BTreeSet::new();
        let mut skipped = Vec::new();
        // 离工作目录近的一层优先：先扫描到的同名命令胜出。
        for base in ancestors(start, self.upward) {
            let (found, failed) = scan_root(&base.join(relative), self.scope, self.max_file_bytes);
            skipped.extend(failed);
            for command in found {
                if seen.insert(command.name.clone()) {
                    commands.push(command);
                }
            }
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
}

/// 从 `start` 开始的目录序列。`upward` 为假时只有 `start` 自己；为真时逐级
/// 向上，直到含有 `.git` 的目录（仓库根目录，包含它自己）。
///
/// 到达用户主目录时停止，并且不包括用户主目录：它下面的 `.cac` 是用户级的
/// 配置，把它当作项目的一层会让用户级的资产以项目级的优先级出现。
fn ancestors(start: &Path, upward: bool) -> Vec<PathBuf> {
    let mut directories = vec![start.to_path_buf()];
    if !upward {
        return directories;
    }
    let home = home_dir();
    let mut current = start;
    while let Some(parent) = current.parent() {
        if parent == current || parent == home {
            break;
        }
        directories.push(parent.to_path_buf());
        if parent.join(".git").exists() || parent.parent().is_none() {
            break;
        }
        current = parent;
    }
    directories
}

impl CommandProvider for FileSystemCommandProvider {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(self.scan(None).iter().map(Self::summary).collect())
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(self.scan(directory).iter().map(Self::summary).collect())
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
        let command = self
            .scan(directory)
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
            .map(|command| CommandDefinition {
                summary: Self::summary(&command),
                content: command.content,
                directory: command.directory,
            })
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn scope(&self) -> ExtensionScope {
        self.scope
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
}

impl CommandCatalog {
    /// 创建一个还没有登记任何来源的空目录。
    pub fn new() -> Self {
        Self {
            providers: Mutex::new(Vec::new()),
            next_provider_id: AtomicU64::new(1),
            retired: AtomicBool::new(false),
        }
    }

    /// 便捷构造函数：为每个来源挂载一个文件系统 Provider。
    pub fn load(config: &CommandConfig) -> Result<Self, ExtensionError> {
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

    fn snapshot(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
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
                    tracing::warn!(provider_id = id, error = %error, "command provider skipped");
                }
            }
        }
        let mut commands: Vec<_> = merged.into_values().collect();
        commands.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(commands)
    }

    fn definition(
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
    let mut commands = Vec::new();
    let mut skipped = Vec::new();
    walk(
        root,
        root,
        scope,
        max_file_bytes,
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
                depth + 1,
                commands,
                skipped,
            );
            continue;
        }
        if !metadata.is_file() || !path.extension().is_some_and(|extension| extension == "md") {
            continue;
        }
        let Some(name) = command_name(root, &path) else {
            continue;
        };
        if validate_command_name(&name).is_err() {
            continue;
        }
        match load_command(&path, &name, scope, max_file_bytes) {
            Ok(command) => commands.push(command),
            Err(error) => {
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
