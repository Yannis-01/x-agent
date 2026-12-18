//! 子代理定义目录及其内置的文件系统来源。
//!
//! 来源（Provider）只负责发现自己能提供的定义，以及在自己的目录里写入和
//! 删除定义；同名裁决、排序和查找由目录负责。其他插件可以通过
//! [`AgentCatalog::register_provider`] 或
//! [`subagent_management_contracts::SubagentCatalogService::register_provider`]
//! 接入新的来源。
//!
//! 项目级来源默认是服务启动时的工作目录。请求指定了另一个工作目录时（见
//! [`SubagentCatalogBackend::list_at`]），项目级来源改为读取那个目录下的
//! `.cac/agents`；内置、插件和用户级来源与工作目录无关，保持不变。

use crate::builtin::{BuiltinAgentProvider, BuiltinConfig};
use codeagent_extension_assets::{
    DEFAULT_MAX_FILE_BYTES, display_path, read_frontmatter_file, read_text_file, split_frontmatter,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};
use subagent_management_contracts::{
    AgentCatalogError, AgentDefinition, AgentFields, AgentProvider, AgentProviderId, AgentScan,
    AgentSource, SubagentCatalogBackend,
};

/// 组合根交给插件的配置。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentConfig {
    /// 用户级目录，通常是 `~/.cac/agents`。
    pub user_root: PathBuf,
    /// 服务启动时的工作目录下的项目级目录，通常是 `<工作目录>/.cac/agents`。
    pub project_root: PathBuf,
    /// 内置定义的开关。
    pub builtins: BuiltinConfig,
    /// 单份定义文件的大小上限。
    pub max_file_bytes: usize,
}

impl SubagentConfig {
    /// 本地服务的默认目录：用户级 `~/.cac/agents`，以及给定工作目录下的
    /// 项目级 `.cac/agents`。
    pub fn for_cwd(cwd: &Path) -> Self {
        Self::new(
            home_dir().join(".cac").join("agents"),
            cwd.join(".cac").join("agents"),
        )
    }

    /// 工作目录无法解析时的配置：保留用户级目录，停用项目级来源。
    ///
    /// 项目级目录指向一个不存在的路径，扫描时得到空列表而不是错误，因此
    /// 用户级定义照常可用，其余服务也不会因为一个目录而无法启动。
    pub fn without_project_root() -> Self {
        Self::new(home_dir().join(".cac").join("agents"), "")
    }

    /// 用给定的两个目录装配配置，其余取默认值。`project_root` 指向项目级的
    /// 定义目录本身（不是项目目录），其余参数见各个字段。
    pub fn new(user_root: impl Into<PathBuf>, project_root: impl Into<PathBuf>) -> Self {
        Self {
            user_root: user_root.into(),
            project_root: project_root.into(),
            builtins: BuiltinConfig::default(),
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

/// 扫描得到的一份定义，连同它在磁盘上的原生路径。
///
/// [`AgentDefinition::path`] 是给人看的展示字符串，不能当路径使用；修改和
/// 删除必须使用这里保存的原生路径。
struct Scanned {
    definition: AgentDefinition,
    file: PathBuf,
}

/// 面向一个来源目录的文件系统 Provider。它在每次查询时重新扫描，因此文件的
/// 变化无需重新加载即可看到。
///
/// 只读取目录下直接的 `.md` 文件：每个文件是一份定义，frontmatter 声明名称，
/// 其后的正文是系统提示。子目录、其他扩展名和符号链接都被忽略。
pub struct FileSystemAgentProvider {
    root: PathBuf,
    source: AgentSource,
    max_file_bytes: usize,
}

impl FileSystemAgentProvider {
    /// 为一个目录创建来源。`root` 是定义文件所在的目录，`source` 决定这个
    /// 来源在同名裁决时的优先级。
    pub fn new(root: impl Into<PathBuf>, source: AgentSource, max_file_bytes: usize) -> Self {
        Self {
            root: root.into(),
            source,
            max_file_bytes,
        }
    }

    fn scan(&self) -> Vec<Scanned> {
        self.scan_reporting().0
    }

    /// 扫描这个目录，连同没能加载的定义文件一起返回。
    ///
    /// 定义文件可以放在这个目录的任意一层子目录里：`review/finder.md` 与
    /// `review/deep/reader.md` 都会被发现，名称仍然取自文件头里的 `name`，
    /// 与文件所在的目录和文件名无关。
    fn scan_reporting(&self) -> (Vec<Scanned>, Vec<(String, String)>) {
        let mut paths = Vec::new();
        collect_markdown_files(&self.root, MAX_SCAN_DEPTH, &mut paths);
        paths.sort();
        let mut agents: Vec<Scanned> = Vec::new();
        let mut skipped = Vec::new();
        for path in paths {
            let entry = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned);
            match load_agent(&path, self.source, self.max_file_bytes) {
                Ok(Some(definition)) => {
                    // 同一个目录里有两份文件声明了同一个名称时，先扫描到的生效。
                    // 文件路径已排序，因此生效的是路径靠前的那一份。
                    if agents
                        .iter()
                        .any(|known| known.definition.name == definition.name)
                    {
                        tracing::warn!(
                            source = %self.source,
                            entry = ?entry,
                            "subagent definition skipped because an earlier file declares the same name"
                        );
                    } else {
                        agents.push(Scanned {
                            definition,
                            file: path,
                        });
                    }
                }
                // 没有声明名称的 Markdown 不是子代理定义。
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        source = %self.source,
                        entry = ?entry,
                        reason = %error,
                        "subagent definition skipped"
                    );
                    // 报告给调用方时用去掉扩展名的文件名定位，不带它所在的路径。
                    let label = entry
                        .as_deref()
                        .and_then(|entry| entry.strip_suffix(".md"))
                        .unwrap_or("unnamed");
                    skipped.push((label.to_owned(), error.to_string()));
                }
            }
        }
        (agents, skipped)
    }

    /// 这个目录里声明了 `name` 的定义及其文件。
    fn locate(&self, name: &str) -> Option<Scanned> {
        self.scan()
            .into_iter()
            .find(|scanned| scanned.definition.name == name)
    }

    /// 写入之后重新读取，确认文件能按读取规则被解析。
    fn read_back(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.get(name).map_err(|error| {
            AgentCatalogError::Unavailable(format!(
                "the written definition could not be read back: {error}"
            ))
        })
    }
}

impl AgentProvider for FileSystemAgentProvider {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        Ok(self
            .scan()
            .into_iter()
            .map(|scanned| scanned.definition)
            .collect())
    }

    fn rescan(&self) -> Result<AgentScan, AgentCatalogError> {
        let (agents, skipped) = self.scan_reporting();
        Ok(AgentScan {
            found: agents
                .into_iter()
                .map(|scanned| scanned.definition.name)
                .collect(),
            skipped,
        })
    }

    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.locate(name)
            .map(|scanned| scanned.definition)
            .ok_or_else(|| AgentCatalogError::NotFound(name.to_owned()))
    }

    fn source(&self) -> AgentSource {
        self.source
    }

    fn create(
        &self,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        crate::edit::validate_name(name)?;
        if fields.description.is_none() || fields.system_prompt.is_none() {
            return Err(crate::edit::invalid(
                name,
                "description and systemPrompt are required to create a definition",
            ));
        }
        let changes = crate::edit::normalize(name, fields)?;
        let file = self.root.join(format!("{name}.md"));
        // 目录里已经有声明了这个名称的文件时不覆盖。目标文件名已经被占用时
        // 也不覆盖，即使那个文件不是一份合法的定义，例如一份缺少名称的参考文档。
        if self.locate(name).is_some() {
            return Err(AgentCatalogError::Conflict(name.to_owned()));
        }
        match fs::symlink_metadata(&file) {
            Ok(_) => return Err(AgentCatalogError::Conflict(name.to_owned())),
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(AgentCatalogError::Unavailable(error.kind().to_string()));
            }
            Err(_) => {}
        }
        write_file(
            &self.root,
            &file,
            &crate::edit::render(name, &changes),
            self.max_file_bytes,
            name,
        )?;
        self.read_back(name)
    }

    fn update(
        &self,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let changes = crate::edit::normalize(name, fields)?;
        let Some(scanned) = self.locate(name) else {
            return Err(AgentCatalogError::NotFound(name.to_owned()));
        };
        // 请求没有提出任何改动时不改写文件，避免无谓地更新它的修改时间。
        if changes.is_empty() {
            return Ok(scanned.definition);
        }
        let raw = read_text_file(&scanned.file, self.max_file_bytes)
            .map_err(|error| AgentCatalogError::Invalid(name.to_owned(), error.to_string()))?;
        let text = split_frontmatter(&raw)
            .map_err(|error| AgentCatalogError::Invalid(name.to_owned(), error.to_string()))?;
        let yaml = crate::edit::edit(name, text.yaml, &changes)?;
        let body = match &changes.system_prompt {
            Some(prompt) => format!("{prompt}\n"),
            None => text.body.to_owned(),
        };
        let content = format!("{}{}{}{}", text.opening, yaml, text.closing, body);
        write_file(
            &self.root,
            &scanned.file,
            &content,
            self.max_file_bytes,
            name,
        )?;
        self.read_back(name)
    }

    fn remove(&self, name: &str) -> Result<Option<AgentDefinition>, AgentCatalogError> {
        let Some(scanned) = self.locate(name) else {
            return Ok(None);
        };
        match fs::remove_file(&scanned.file) {
            Ok(()) => Ok(Some(scanned.definition)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(AgentCatalogError::Unavailable(error.kind().to_string())),
        }
    }
}

/// 扫描定义文件时最多向下进入的子目录层数。
const MAX_SCAN_DEPTH: usize = 8;

/// 收集 `directory` 里及其子目录中的 Markdown 文件，至多向下 `depth` 层。
///
/// 用 `symlink_metadata` 判断的是目录项本身：符号链接既不当作文件读取，也不
/// 跟随它进入其他目录，所以读取不会超出 `directory` 所在的目录树，也不会被
/// 指回上层的链接带入循环。读不出来的目录项直接跳过。
fn collect_markdown_files(directory: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        let file_type = metadata.file_type();
        if file_type.is_file() {
            if path.extension().is_some_and(|extension| extension == "md") {
                out.push(path);
            }
        } else if file_type.is_dir() && depth > 0 {
            collect_markdown_files(&path, depth - 1, out);
        }
    }
}

fn load_agent(
    file: &Path,
    source: AgentSource,
    max_file_bytes: usize,
) -> Result<Option<AgentDefinition>, AgentCatalogError> {
    let label = || {
        file.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("unnamed")
    };
    let frontmatter = read_frontmatter_file(file, max_file_bytes)
        .map_err(|error| AgentCatalogError::Invalid(label().to_owned(), error.to_string()))?;
    crate::definition::parse_definition(&frontmatter, source, &display_path(file), label())
}

/// 写入一份定义文件。
///
/// 先写到同目录下的临时文件再改名：扫描方每次查询都会读取目录，直接写入
/// 会让它读到只写了一半的内容。改名失败时删除临时文件，不留残余。
fn write_file(
    root: &Path,
    file: &Path,
    content: &str,
    max_file_bytes: usize,
    name: &str,
) -> Result<(), AgentCatalogError> {
    // 读取方对文件大小有上限，超过上限的定义写进去也读不出来。
    if content.len() > max_file_bytes.clamp(1, DEFAULT_MAX_FILE_BYTES) {
        return Err(crate::edit::invalid(name, "the definition is too large"));
    }
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(root)?;
        let temporary = file.with_extension("md.tmp");
        fs::write(&temporary, content)?;
        if let Err(error) = fs::rename(&temporary, file) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        Ok(())
    };
    write().map_err(|error| AgentCatalogError::Unavailable(error.kind().to_string()))
}

struct RegisteredProvider {
    id: AgentProviderId,
    provider: Arc<dyn AgentProvider>,
    source: AgentSource,
    priority: u32,
}

/// 定义目录：同名裁决、查找和写入的所有者。
///
/// 来源按 [`AgentSource`] 的优先级排列（内置最优先，项目级优先于用户级），
/// 同一来源内按 `priority()` 降序，最后按注册顺序。来源列表按这个键排序，
/// 因此第一个提供某个名称的来源就是胜出者。
///
/// 写入只作用于请求指定的来源目录，不做同名裁决：修改或删除用户级的定义
/// 不会碰到项目级的同名定义。
#[derive(Default)]
pub struct AgentCatalog {
    providers: Mutex<Vec<RegisteredProvider>>,
    /// 串行化对定义文件的写入。“检查是否已存在”和“写入”之间不能被另一个
    /// 写入插进来，否则两次同名的新建都会成功，后写的覆盖先写的。
    writing: Mutex<()>,
    next_provider_id: AtomicU64,
    /// 读取和写入定义文件时的大小上限；`0` 表示还没有按配置装配来源。
    max_file_bytes: AtomicUsize,
}

impl AgentCatalog {
    /// 不带任何来源的目录。
    pub fn new() -> Self {
        Self::default()
    }

    /// 按配置装配来源：内置定义、项目级目录和用户级目录。
    pub fn load(config: &SubagentConfig) -> Self {
        let catalog = Self::new();
        catalog
            .max_file_bytes
            .store(config.max_file_bytes, Ordering::Relaxed);
        if !config.builtins.disabled {
            catalog.register_provider(Arc::new(BuiltinAgentProvider::new(&config.builtins)));
        }
        catalog.register_provider(Arc::new(FileSystemAgentProvider::new(
            &config.project_root,
            AgentSource::Project,
            config.max_file_bytes,
        )));
        catalog.register_provider(Arc::new(FileSystemAgentProvider::new(
            &config.user_root,
            AgentSource::User,
            config.max_file_bytes,
        )));
        catalog
    }

    /// 登记一个定义来源，返回它的登记编号；用 [`Self::unregister_provider`]
    /// 和这个编号可以注销它。
    pub fn register_provider(&self, provider: Arc<dyn AgentProvider>) -> AgentProviderId {
        let id = self.next_provider_id.fetch_add(1, Ordering::Relaxed);
        let source = provider.source();
        let priority = provider.priority();
        if let Ok(mut providers) = self.providers.lock() {
            // 第一个排在 newcomer 之后的来源之前插入；稳定插入使注册顺序成为
            // 最终的决胜键。
            let index = providers
                .iter()
                .position(|entry| {
                    entry.source > source || (entry.source == source && entry.priority < priority)
                })
                .unwrap_or(providers.len());
            providers.insert(
                index,
                RegisteredProvider {
                    id,
                    provider,
                    source,
                    priority,
                },
            );
        }
        id
    }

    /// 注销之前登记的定义来源。
    pub fn unregister_provider(&self, id: AgentProviderId) {
        // 在锁内只摘除注册项，等锁释放后再销毁它：注册项可能持有 Provider 的
        // 最后一个 `Arc`，而 Provider 的析构可能回头访问同一个目录。
        let removed = match self.providers.lock() {
            Ok(mut providers) => providers
                .extract_if(.., |entry| entry.id == id)
                .collect::<Vec<_>>(),
            Err(_) => return,
        };
        drop(removed);
    }

    /// 在锁内复制有序的来源引用，返回时锁已释放。
    ///
    /// 来源的回调是外部 Provider 的实现，可能在执行中回头读取同一个目录，
    /// 所以回调一律在锁外执行。
    fn provider_snapshot(&self) -> Result<Vec<Arc<dyn AgentProvider>>, AgentCatalogError> {
        let providers = self.providers.lock().map_err(|_| {
            AgentCatalogError::Unavailable("subagent provider lock is poisoned".to_owned())
        })?;
        Ok(providers
            .iter()
            .map(|entry| Arc::clone(&entry.provider))
            .collect())
    }

    /// 提供某个来源的 Provider。内置来源只读，没有对应目录的来源则不存在；
    /// 这两种情况分别由 Provider 的默认实现和这里的查找结果拒绝写入。
    fn provider_for(
        &self,
        source: AgentSource,
    ) -> Result<Arc<dyn AgentProvider>, AgentCatalogError> {
        self.provider_snapshot()?
            .into_iter()
            .find(|provider| provider.source() == source)
            .ok_or_else(|| {
                AgentCatalogError::Unsupported(format!(
                    "no directory provides {} definitions",
                    source
                ))
            })
    }

    /// 请求指定了工作目录时，项目级来源改为读取 `directory/.cac/agents`，
    /// 不再使用服务启动时的工作目录。其余来源与这个目录无关，保持不变。
    ///
    /// 按名称查找时仍然先查内置和插件来源，所以内置定义不会被另一个目录里
    /// 的同名文件覆盖。
    fn project_provider_at(&self, directory: &Path) -> Arc<dyn AgentProvider> {
        let max_file_bytes = match self.max_file_bytes.load(Ordering::Relaxed) {
            0 => DEFAULT_MAX_FILE_BYTES,
            limit => limit,
        };
        Arc::new(FileSystemAgentProvider::new(
            directory.join(".cac").join("agents"),
            AgentSource::Project,
            max_file_bytes,
        ))
    }

    /// 有序的来源引用，与 [`Self::provider_snapshot`] 相同；给出 `directory`
    /// 时，项目级来源换成 [`Self::project_provider_at`]。
    fn providers_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<Arc<dyn AgentProvider>>, AgentCatalogError> {
        let Some(directory) = directory else {
            return self.provider_snapshot();
        };
        let project = self.project_provider_at(directory);
        Ok(self
            .provider_snapshot()?
            .into_iter()
            .map(|provider| {
                if provider.source() == AgentSource::Project {
                    Arc::clone(&project)
                } else {
                    provider
                }
            })
            .collect())
    }

    /// 与 [`Self::provider_for`] 相同；给出 `directory` 时，项目级来源换成
    /// [`Self::project_provider_at`]。
    fn provider_for_at(
        &self,
        source: AgentSource,
        directory: Option<&Path>,
    ) -> Result<Arc<dyn AgentProvider>, AgentCatalogError> {
        match (source, directory) {
            (AgentSource::Project, Some(directory)) => Ok(self.project_provider_at(directory)),
            _ => self.provider_for(source),
        }
    }

    fn begin_write(&self) -> Result<MutexGuard<'_, ()>, AgentCatalogError> {
        self.writing.lock().map_err(|_| {
            AgentCatalogError::Unavailable("subagent write lock is poisoned".to_owned())
        })
    }

    /// 是否有内置定义叫这个名字。
    fn is_builtin(&self, name: &str) -> Result<bool, AgentCatalogError> {
        Ok(self.provider_snapshot()?.iter().any(|provider| {
            provider.source() == AgentSource::Builtin && provider.get(name).is_ok()
        }))
    }
}

impl SubagentCatalogBackend for AgentCatalog {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        self.list_at(None)
    }

    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.get_at(name, None)
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        let providers = self.providers_at(directory)?;
        let mut merged = BTreeMap::new();
        for provider in &providers {
            match provider.list() {
                Ok(agents) => {
                    for agent in agents {
                        // 来源按最优优先排序；第一个声明者胜出。
                        merged.entry(agent.name.clone()).or_insert(agent);
                    }
                }
                Err(error) => tracing::warn!(
                    source = %provider.source(),
                    error = %error,
                    "subagent provider skipped"
                ),
            }
        }
        Ok(merged.into_values().collect())
    }

    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let providers = self.providers_at(directory)?;
        for provider in &providers {
            match provider.get(name) {
                Ok(agent) => return Ok(agent),
                Err(AgentCatalogError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(AgentCatalogError::NotFound(name.to_owned()))
    }

    fn create(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.create_at(source, name, fields, None)
    }

    fn update(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.update_at(source, name, fields, None)
    }

    fn remove(
        &self,
        source: AgentSource,
        name: &str,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.remove_at(source, name, None)
    }

    fn create_at(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        // 内置定义优先于任何文件，与它同名的文件永远不会生效，所以不允许新建。
        if self.is_builtin(name)? {
            return Err(AgentCatalogError::Conflict(name.to_owned()));
        }
        let _writing = self.begin_write()?;
        self.provider_for_at(source, directory)?
            .create(name, fields)
    }

    fn update_at(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let _writing = self.begin_write()?;
        self.provider_for_at(source, directory)?
            .update(name, fields)
    }

    fn remove_at(
        &self,
        source: AgentSource,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let _writing = self.begin_write()?;
        self.provider_for_at(source, directory)?
            .remove(name)?
            .ok_or_else(|| AgentCatalogError::NotFound(name.to_owned()))
    }

    fn register_provider(&self, provider: Arc<dyn AgentProvider>) -> AgentProviderId {
        AgentCatalog::register_provider(self, provider)
    }

    fn unregister_provider(&self, id: AgentProviderId) {
        AgentCatalog::unregister_provider(self, id)
    }

    /// 与列出时一样按来源的顺序合并：第一个声明某个名称的来源胜出，名称只
    /// 计一次。某个来源读不出来时记为一条失败，其余来源照常统计。
    fn rescan(&self, sources: &[AgentSource]) -> Result<AgentScan, AgentCatalogError> {
        let providers = self.provider_snapshot()?;
        let mut merged = BTreeSet::new();
        let mut skipped = Vec::new();
        for provider in &providers {
            if !sources.contains(&provider.source()) {
                continue;
            }
            match provider.rescan() {
                Ok(scan) => {
                    merged.extend(scan.found);
                    skipped.extend(scan.skipped);
                }
                Err(error) => {
                    tracing::warn!(
                        source = %provider.source(),
                        error = %error,
                        "subagent provider skipped"
                    );
                    skipped.push((format!("{} source", provider.source()), error.to_string()));
                }
            }
        }
        Ok(AgentScan {
            found: merged.into_iter().collect(),
            skipped,
        })
    }
}
