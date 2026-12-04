//! 命令注册表及其内置的文件系统 Provider。
//!
//! Provider 负责发现；注册表负责合并顺序和渲染。
//! 其他插件可以通过
//! [`CommandCatalog::register_provider`] / [`skill_command_contracts::CommandCatalogService::register_provider`] 接入新来源。

use codeagent_extension_assets::{
    AssetError, DEFAULT_MAX_FILE_BYTES, display_path, read_frontmatter_file, validate_command_name,
};
use skill_command_contracts::{CommandCatalogBackend, ExtensionProviderId};
use skill_command_contracts::{
    CommandDefinition, CommandProvider, CommandSummary, ExtensionError, ExtensionScope,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Debug)]
pub struct CommandConfig {
    pub user_root: PathBuf,
    pub project_root: PathBuf,
    pub max_file_bytes: usize,
}

impl CommandConfig {
    pub fn for_cwd(cwd: &Path) -> Self {
        Self {
            user_root: home_dir().join(".cac").join("commands"),
            project_root: cwd.join(".cac").join("commands"),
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

    pub fn new(user_root: impl Into<PathBuf>, project_root: impl Into<PathBuf>) -> Self {
        Self {
            user_root: user_root.into(),
            project_root: project_root.into(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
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
    /// 资产在磁盘上的原生路径，仅供删除使用。
    ///
    /// `path` 是展示字符串，目录分隔符已被统一成正斜杠；在 Unix 上反斜杠
    /// 可以是文件名的一部分，所以不能拿 `path` 当文件路径用。
    native_path: PathBuf,
}

/// 面向单个 scope 的内置目录 Provider。它在每次查询时重新扫描，
/// 因此文件变化无需重新加载即可看到；目录足够小，这样做的开销可以忽略。
/// 每个 scope 挂载一个 Provider；重名由注册表裁决，
/// 因此这个 Provider 不需要知道其他 Provider 的存在。
pub struct FileSystemCommandProvider {
    root: PathBuf,
    scope: ExtensionScope,
    max_file_bytes: usize,
}

impl FileSystemCommandProvider {
    pub fn new(root: impl Into<PathBuf>, scope: ExtensionScope, max_file_bytes: usize) -> Self {
        Self {
            root: root.into(),
            scope,
            max_file_bytes,
        }
    }

    pub fn user(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::User, DEFAULT_MAX_FILE_BYTES)
    }

    pub fn project(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::Project, DEFAULT_MAX_FILE_BYTES)
    }

    fn scan(&self) -> Vec<LoadedCommand> {
        scan_root(&self.root, self.scope, self.max_file_bytes)
    }

    fn summary(command: &LoadedCommand) -> CommandSummary {
        CommandSummary {
            name: command.name.clone(),
            description: command.description.clone(),
            scope: command.scope,
            path: command.path.clone(),
        }
    }
}

impl CommandProvider for FileSystemCommandProvider {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(self.scan().iter().map(Self::summary).collect())
    }

    /// 删除时使用发现阶段记录的原生路径。命令都是单个 `.md` 文件。
    fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        let command = self
            .scan()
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
        let command = self
            .scan()
            .into_iter()
            .find(|command| command.name == name)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))?;
        Ok(CommandDefinition {
            summary: Self::summary(&command),
            content: command.content,
        })
    }

    fn scope(&self) -> ExtensionScope {
        self.scope
    }
}

struct RegisteredCommandProvider {
    id: ExtensionProviderId,
    provider: std::sync::Arc<dyn CommandProvider>,
    scope: ExtensionScope,
    priority: u32,
}

/// 在锁内复制出来的一份 Provider 引用，按裁决顺序排列。
type ProviderRefs = Vec<(ExtensionProviderId, Arc<dyn CommandProvider>)>;

/// 合并的所有者。重名按 scope 裁决（`Project` 胜过 `User`），
/// 再按 Provider 的 `priority()`，最后按注册顺序。
pub struct CommandCatalog {
    providers: Mutex<Vec<RegisteredCommandProvider>>,
    next_provider_id: AtomicU64,
    /// 这份目录所属的代次已经退役，不再允许它删除文件。
    ///
    /// 退役的目录仍可能被调用方持有的句柄引用。新一代的目录正在使用同一个
    /// 目录下的资产，旧句柄如果还能删除文件，就会把新目录正在使用的资产删掉。
    retired: std::sync::atomic::AtomicBool,
}

impl CommandCatalog {
    pub fn new() -> Self {
        Self {
            providers: Mutex::new(Vec::new()),
            next_provider_id: AtomicU64::new(1),
            retired: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 便捷构造函数：每个 scope 一个文件系统 Provider。
    pub fn load(config: &CommandConfig) -> Result<Self, ExtensionError> {
        let catalog = Self::new();
        catalog.register_provider(std::sync::Arc::new(FileSystemCommandProvider::new(
            &config.user_root,
            ExtensionScope::User,
            config.max_file_bytes,
        )));
        catalog.register_provider(std::sync::Arc::new(FileSystemCommandProvider::new(
            &config.project_root,
            ExtensionScope::Project,
            config.max_file_bytes,
        )));
        Ok(catalog)
    }

    pub fn register_provider(
        &self,
        provider: std::sync::Arc<dyn CommandProvider>,
    ) -> ExtensionProviderId {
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

    fn snapshot(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        let providers = self.provider_snapshot()?;
        let mut merged = BTreeMap::new();
        for (id, provider) in &providers {
            match provider.list() {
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

    fn definition(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        let providers = self.provider_snapshot()?;
        for (_, provider) in &providers {
            match provider.get(name) {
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
        self.snapshot()
    }

    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        self.definition(name)
    }

    fn load(&self, name: &str) -> Result<String, ExtensionError> {
        Ok(self.definition(name)?.content)
    }

    fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        // 退役的目录不再删除文件：它的句柄可能仍被调用方持有，而新一代的目录
        // 正在使用同一个目录下的资产，旧句柄删掉它们会让新目录的资产消失。
        if self.retired.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ExtensionError::Unavailable(
                "command catalogue is retired".to_owned(),
            ));
        }
        // 先确定是哪个 Provider 提供了这个命令，再让同一个 Provider 删除：
        // 只有它持有资产的原生路径。
        let providers = self.provider_snapshot()?;
        for (_, provider) in &providers {
            match provider.get(name) {
                Ok(_) => return provider.remove(name),
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }

    fn retire(&self) {
        self.retired
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn register_provider(
        &self,
        provider: std::sync::Arc<dyn CommandProvider>,
    ) -> ExtensionProviderId {
        CommandCatalog::register_provider(self, provider)
    }

    fn unregister_provider(&self, id: ExtensionProviderId) {
        CommandCatalog::unregister_provider(self, id);
    }
}

fn scan_root(root: &Path, scope: ExtensionScope, max_file_bytes: usize) -> Vec<LoadedCommand> {
    let mut commands = Vec::new();
    walk(root, root, scope, max_file_bytes, 0, &mut commands);
    commands
}

fn walk(
    root: &Path,
    directory: &Path,
    scope: ExtensionScope,
    max_file_bytes: usize,
    depth: usize,
    commands: &mut Vec<LoadedCommand>,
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
            walk(root, &path, scope, max_file_bytes, depth + 1, commands);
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
    Ok(LoadedCommand {
        name: name.to_owned(),
        description,
        scope,
        path: display_path(path),
        content,
        native_path: path.to_path_buf(),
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
