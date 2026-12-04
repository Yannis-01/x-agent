//! 技能注册表及其内置的文件系统 Provider。
//!
//! 这种拆分呼应参考 harness 的设计：Provider 只负责发现和加载
//! 候选项，注册表负责合并顺序、可见性和提示词渲染。
//! 其他插件可以通过
//! [`SkillCatalog::register_provider`] / [`skill_command_contracts::SkillCatalogService::register_provider`] 接入新来源。

use codeagent_extension_assets::{
    AssetError, DEFAULT_MAX_FILE_BYTES, display_path, read_frontmatter_file, validate_skill_name,
};
use serde::{Deserialize, Serialize};
use skill_command_contracts::{
    ExtensionError, ExtensionScope, SkillDefinition, SkillProvider, SkillSummary,
};
use skill_command_contracts::{ExtensionProviderId, SkillCatalogBackend};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// 组合根交给插件的配置。
#[derive(Clone, Debug)]
pub struct SkillConfig {
    pub user_root: PathBuf,
    pub project_root: PathBuf,
    /// 可选的 JSON 状态文件，记录技能的启用/禁用状态。
    pub state_path: Option<PathBuf>,
    pub max_file_bytes: usize,
}

impl SkillConfig {
    /// 本地服务的默认根目录：用户级 `~/.cac/skills`，
    /// 以及进程工作目录下的项目级 `.cac/skills`。
    pub fn for_data_dir(data_dir: &Path) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            user_root: home_dir().join(".cac").join("skills"),
            project_root: cwd.join(".cac").join("skills"),
            state_path: Some(data_dir.join("extensions").join("skills.json")),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    pub fn new(user_root: impl Into<PathBuf>, project_root: impl Into<PathBuf>) -> Self {
        Self {
            user_root: user_root.into(),
            project_root: project_root.into(),
            state_path: None,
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

/// 面向单个 scope 的内置目录 Provider。它在每次查询时重新扫描，
/// 因此文件变化无需重新加载即可看到；目录足够小，这样做的
/// 开销可以忽略。它刻意不保存可见性状态：技能是启用还是禁用
/// 只由注册表决定。
///
/// 每个 scope（`User`、`Project`）挂载一个 Provider；重名按 scope
/// 裁决，因此这个 Provider 不需要知道其他 Provider 的存在。
pub struct FileSystemSkillProvider {
    root: PathBuf,
    scope: ExtensionScope,
    max_file_bytes: usize,
}

#[derive(Clone, Debug)]
struct LoadedSkill {
    name: String,
    description: String,
    when_to_use: Option<String>,
    version: Option<String>,
    scope: ExtensionScope,
    path: String,
    content: String,
    /// 发现阶段判定出的资产形态：目录形式还是单文件形式。删除时据此
    /// 决定移除整个目录还是只移除一个文件，不再从文件名推断。
    is_bundle: bool,
    /// 资产在磁盘上的原生路径，仅供删除使用。
    ///
    /// `path` 是展示字符串，目录分隔符已被统一成正斜杠；在 Unix 上反斜杠
    /// 可以是文件名的一部分，所以不能拿 `path` 当文件路径用。
    native_path: PathBuf,
}

impl FileSystemSkillProvider {
    pub fn new(root: impl Into<PathBuf>, scope: ExtensionScope, max_file_bytes: usize) -> Self {
        Self {
            root: root.into(),
            scope,
            max_file_bytes,
        }
    }

    /// 便捷构造：使用默认文件大小上限的 user scope Provider。
    pub fn user(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::User, DEFAULT_MAX_FILE_BYTES)
    }

    /// 便捷构造：使用默认文件大小上限的 project scope Provider。
    pub fn project(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::Project, DEFAULT_MAX_FILE_BYTES)
    }

    fn scan(&self) -> Vec<LoadedSkill> {
        scan_root(&self.root, self.scope, self.max_file_bytes)
    }

    fn summary(skill: &LoadedSkill) -> SkillSummary {
        SkillSummary {
            name: skill.name.clone(),
            description: skill.description.clone(),
            when_to_use: skill.when_to_use.clone(),
            version: skill.version.clone(),
            scope: skill.scope,
            // 可见性属于注册表状态；Provider 始终把候选报告为可见，
            // 由注册表覆盖该字段。
            enabled: true,
            path: skill.path.clone(),
            is_bundle: skill.is_bundle,
        }
    }
}

impl SkillProvider for FileSystemSkillProvider {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(self.scan().iter().map(Self::summary).collect())
    }

    /// 删除时使用发现阶段记录的原生路径。目录形式的技能连目录一起删除，
    /// 否则会留下一个空目录；单文件形式的技能只删除这一个文件。
    fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        let skill = self
            .scan()
            .into_iter()
            .find(|skill| skill.name == name)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))?;
        let target = if skill.is_bundle {
            // 目录形式：`native_path` 指向 `<name>/SKILL.md`，删除它所在的目录。
            skill
                .native_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or(skill.native_path)
        } else {
            skill.native_path
        };
        match remove_any(&target) {
            Ok(removed) => Ok(removed),
            Err(error) => Err(ExtensionError::Unavailable(error.kind().to_string())),
        }
    }

    /// 新建一个目录形式的空技能 `<name>/SKILL.md`，带最小的 frontmatter，
    /// 正文留待补充。同名技能（目录形式或单文件形式）已经存在时，只有允许
    /// 覆盖才替换它，否则什么都不写。
    fn add(&self, name: &str, overwrite: bool) -> Result<bool, ExtensionError> {
        validate_skill_name(name)
            .map_err(|error| ExtensionError::Invalid(name.to_owned(), error.to_string()))?;
        let directory = self.root.join(name);
        let file = directory.join("SKILL.md");
        let single_file = self.root.join(format!("{name}.md"));
        if (file.is_file() || single_file.is_file()) && !overwrite {
            return Ok(false);
        }
        let unavailable = |error: std::io::Error| {
            ExtensionError::Unavailable(format!(
                "skill file could not be written: {}",
                error.kind()
            ))
        };
        // 覆盖时先清掉原有的一份，目录形式连目录一起清，避免留下旧文件。
        for stale in [&directory, &single_file] {
            if stale.exists() {
                remove_any(stale).map_err(unavailable)?;
            }
        }
        fs::create_dir_all(&directory).map_err(unavailable)?;
        fs::write(&file, empty_skill(name)).map_err(unavailable)?;
        Ok(true)
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        let skill = self
            .scan()
            .into_iter()
            .find(|skill| skill.name == name)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))?;
        Ok(SkillDefinition {
            summary: Self::summary(&skill),
            content: skill.content,
        })
    }

    fn scope(&self) -> ExtensionScope {
        self.scope
    }
}

struct RegisteredSkillProvider {
    id: ExtensionProviderId,
    provider: std::sync::Arc<dyn SkillProvider>,
    scope: ExtensionScope,
    priority: u32,
}

/// 在锁内复制出来的一份 Provider 引用，按裁决顺序排列。
type ProviderRefs = Vec<(ExtensionProviderId, Arc<dyn SkillProvider>)>;

/// 禁用状态与目录的写入资格，由同一把锁保护。
///
/// `retired` 与 `names` 放在一起，是为了让“撤销旧代次的写入资格”和“旧代次
/// 正在进行的写入”互斥：目录退役时，任何已经开始的写入都已经结束，之后
/// 开始的写入都会看到 `retired` 并被拒绝。
#[derive(Default)]
struct DisabledState {
    names: BTreeSet<String>,
    /// 这份目录所属的代次已经退役，不再允许它改写状态文件。
    ///
    /// 退役的目录仍可能被调用方持有的句柄引用。它的内存里是一份旧的禁用
    /// 集合；如果还允许它写入，就会把新一代目录已经确认的状态整份覆盖掉。
    retired: bool,
}

/// 合并、可见性和渲染的所有者。重名按 scope 裁决
/// （`Project` 胜过 `User`），再按 Provider 的 `priority()`，
/// 最后按注册顺序。Provider 列表按该键排序，因此
/// 第一个认识某名称的 Provider 即为胜出者。
pub struct SkillCatalog {
    providers: Mutex<Vec<RegisteredSkillProvider>>,
    disabled: Mutex<DisabledState>,
    state_path: Option<PathBuf>,
    next_provider_id: AtomicU64,
}

impl SkillCatalog {
    /// 不带校验的构造函数：状态文件读不出来时按“没有禁用过任何技能”处理。
    /// 服务端启动请使用 [`Self::load`]，它会把读取失败当作错误。
    pub fn new(state_path: Option<PathBuf>) -> Self {
        // 先读状态文件再交出 `state_path`，否则同一个表达式里它会先被移动、再用到。
        let disabled = read_disabled(state_path.as_deref()).unwrap_or_default();
        Self::with_disabled(state_path, disabled)
    }

    /// 用一份已经读好的禁用集合构造目录，不再读状态文件。
    fn with_disabled(state_path: Option<PathBuf>, names: BTreeSet<String>) -> Self {
        Self {
            providers: Mutex::new(Vec::new()),
            disabled: Mutex::new(DisabledState {
                names,
                retired: false,
            }),
            state_path,
            next_provider_id: AtomicU64::new(1),
        }
    }

    /// 这份目录是否已经退役。在与退役相同的锁内读取标记。
    fn is_retired(&self) -> Result<bool, ExtensionError> {
        let disabled = self
            .disabled
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        Ok(disabled.retired)
    }

    /// 便捷构造函数：每个 scope 一个文件系统 Provider。
    ///
    /// 先读取禁用状态，读取失败就返回错误。状态文件存在却读不出来（被占用、
    /// 权限不足、内容损坏）时，如果按空集合继续，此前被用户禁用的技能会在
    /// 重启后全部恢复为启用，而用户对此毫不知情。这里宁可让启动明确失败。
    /// 只有状态文件确实不存在时才使用空集合。
    ///
    /// 状态文件只读这一次，读到的集合直接用于构造目录。之前这里读完后调用
    /// [`Self::new`]，后者会再读一次并在失败时回退为空集合，于是第一次读取
    /// 成功、第二次失败时，已禁用的技能仍会在重启后恢复为启用。
    pub fn load(config: &SkillConfig) -> Result<Self, ExtensionError> {
        let disabled = read_disabled(config.state_path.as_deref())?;
        let catalog = Self::with_disabled(config.state_path.clone(), disabled);
        catalog.register_provider(std::sync::Arc::new(FileSystemSkillProvider::new(
            &config.user_root,
            ExtensionScope::User,
            config.max_file_bytes,
        )));
        catalog.register_provider(std::sync::Arc::new(FileSystemSkillProvider::new(
            &config.project_root,
            ExtensionScope::Project,
            config.max_file_bytes,
        )));
        Ok(catalog)
    }

    pub fn register_provider(
        &self,
        provider: std::sync::Arc<dyn SkillProvider>,
    ) -> ExtensionProviderId {
        let id = self.next_provider_id.fetch_add(1, Ordering::Relaxed);
        let scope = provider.scope();
        let priority = provider.priority();
        if let Ok(mut providers) = self.providers.lock() {
            // 先按 scope 降序，再按 priority 降序，最后按 id 升序。
            // 使用稳定插入，使注册顺序成为最终的决胜键。
            let index = providers
                .iter()
                .position(|entry| (entry.scope, entry.priority) < (scope, priority))
                .unwrap_or(providers.len());
            providers.insert(
                index,
                RegisteredSkillProvider {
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
    /// 同一个目录。持有非重入的 `providers` 锁去调用回调，会让这类回调等待
    /// 自己正持有的锁。所以回调一律在锁外执行。
    fn provider_snapshot(&self) -> Result<ProviderRefs, ExtensionError> {
        let providers = self
            .providers
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill provider lock is poisoned".into()))?;
        Ok(providers
            .iter()
            .map(|entry| (entry.id, Arc::clone(&entry.provider)))
            .collect())
    }

    fn snapshot(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        let providers = self.provider_snapshot()?;
        let mut merged = BTreeMap::new();
        for (id, provider) in &providers {
            match provider.list() {
                Ok(skills) => {
                    for skill in skills {
                        // Provider 按最优优先排序；第一个声明者胜出。
                        merged.entry(skill.name.clone()).or_insert(skill);
                    }
                }
                Err(error) => {
                    tracing::warn!(provider_id = id, error = %error, "skill provider skipped");
                }
            }
        }
        let disabled = self
            .disabled
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        let mut skills: Vec<_> = merged
            .into_values()
            .map(|mut skill| {
                skill.enabled = !disabled.names.contains(&skill.name);
                skill
            })
            .collect();
        skills.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(skills)
    }

    fn definition(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        let providers = self.provider_snapshot()?;
        for (_, provider) in &providers {
            match provider.get(name) {
                Ok(mut definition) => {
                    definition.summary.enabled = self.enabled(name)?;
                    return Ok(definition);
                }
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }

    fn enabled(&self, name: &str) -> Result<bool, ExtensionError> {
        let disabled = self
            .disabled
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        Ok(!disabled.names.contains(name))
    }
}

impl SkillCatalogBackend for SkillCatalog {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.snapshot()
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.definition(name)
    }

    fn get_in_scope(
        &self,
        name: &str,
        scope: ExtensionScope,
    ) -> Result<SkillDefinition, ExtensionError> {
        // 只在声明了该作用域的 Provider 里查找，所以被同名裁决覆盖掉的资产
        // 也能被精确定位。同一作用域内仍按优先级、注册顺序取第一个命中者。
        let providers = self.provider_snapshot()?;
        for (_, provider) in &providers {
            if provider.scope() != scope {
                continue;
            }
            match provider.get(name) {
                Ok(mut definition) => {
                    definition.summary.enabled = self.enabled(name)?;
                    return Ok(definition);
                }
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }

    fn remove_in_scope(&self, name: &str, scope: ExtensionScope) -> Result<bool, ExtensionError> {
        // 退役的目录不再删除文件：它的句柄可能仍被调用方持有，而新一代的目录
        // 正在使用同一个目录下的资产，旧句柄删掉它们会让新目录的资产消失。
        // 检查与退役在同一把锁内，两者不会交错进行。
        if self.is_retired()? {
            return Err(ExtensionError::Unavailable(
                "skill catalogue is retired".to_owned(),
            ));
        }
        // 先确定该作用域里是哪个 Provider 提供了这个技能，再让同一个 Provider
        // 删除：只有它持有资产的原生路径。该作用域里没有同名资产时返回
        // NotFound，不会退而删除另一个作用域里的副本。
        let providers = self.provider_snapshot()?;
        for (_, provider) in &providers {
            if provider.scope() != scope {
                continue;
            }
            match provider.get(name) {
                Ok(_) => return provider.remove(name),
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }

    fn add_in_scope(
        &self,
        name: &str,
        scope: ExtensionScope,
        overwrite: bool,
    ) -> Result<bool, ExtensionError> {
        // 与删除一样，退役的目录不再新建文件。
        if self.is_retired()? {
            return Err(ExtensionError::Unavailable(
                "skill catalogue is retired".to_owned(),
            ));
        }
        // 新建交给挂在该作用域上的来源完成，不做同名裁决。
        let providers = self.provider_snapshot()?;
        for (_, provider) in &providers {
            if provider.scope() != scope {
                continue;
            }
            return provider.add(name, overwrite);
        }
        Err(ExtensionError::Unsupported(format!(
            "no skill source is mounted for the {scope} scope"
        )))
    }

    fn load(&self, name: &str) -> Result<String, ExtensionError> {
        if !self.enabled(name)? {
            return Err(ExtensionError::Disabled(name.to_owned()));
        }
        Ok(self.definition(name)?.content)
    }

    fn set_enabled(&self, name: &str, enabled: bool) -> Result<SkillSummary, ExtensionError> {
        // 在持久化切换状态之前，先确认该名称当前可解析，并保留这次查到的摘要。
        let mut summary = self.definition(name)?.summary;
        let mut disabled = self
            .disabled
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        // 退役的目录不再有写入资格。它的内存里是一份旧的禁用集合，写回去会把
        // 新一代目录已经确认的状态整份覆盖掉。检查与写入在同一把锁内，所以
        // 它和“退役”是互斥的：退役之后开始的写入一定看得到 `retired`。
        if disabled.retired {
            return Err(ExtensionError::Unavailable(
                "skill catalogue is retired".to_owned(),
            ));
        }
        let previous = disabled.names.clone();
        if enabled {
            disabled.names.remove(name);
        } else {
            disabled.names.insert(name.to_owned());
        }
        if let Err(error) = write_disabled(self.state_path.as_deref(), &disabled.names) {
            disabled.names = previous;
            return Err(error);
        }
        drop(disabled);
        // 回执使用首次查到的摘要和本次提交的状态，不再重新查找：文件型来源
        // 每次查询都重新扫描目录，资产在落盘之后、复查之前消失的话，重新查找
        // 会返回 NotFound，而磁盘上的状态其实已经改变。
        summary.enabled = enabled;
        Ok(summary)
    }

    fn retire(&self) {
        // 在与写入相同的锁内撤销写入资格。取得这把锁时，任何已经开始的
        // 写入都已经结束；之后开始的写入会看到标记并被拒绝。
        if let Ok(mut disabled) = self.disabled.lock() {
            disabled.retired = true;
        }
    }

    fn register_provider(
        &self,
        provider: std::sync::Arc<dyn SkillProvider>,
    ) -> ExtensionProviderId {
        SkillCatalog::register_provider(self, provider)
    }

    fn unregister_provider(&self, id: ExtensionProviderId) {
        SkillCatalog::unregister_provider(self, id);
    }
}

fn scan_root(root: &Path, scope: ExtensionScope, max_file_bytes: usize) -> Vec<LoadedSkill> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    let mut skills = Vec::new();
    for path in paths {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                // 不记录完整路径：它包含用户主目录或项目位置。作用域加上条目名
                // 足以定位是哪一项出了问题。
                tracing::warn!(
                    scope = %scope,
                    entry = ?path.file_name().and_then(|name| name.to_str()),
                    error = %error,
                    "skill entry skipped"
                );
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        // 形态在这里由文件系统判定（目录还是普通文件），并显式传给加载器。
        // 下游一律使用这个判定，不再从文件名推断：根目录下直接放置的
        // `SKILL.md` 是单文件技能，按文件名推断会把它当成目录形式的技能。
        let (file, directory, is_bundle) = if metadata.is_dir() {
            let file = path.join("SKILL.md");
            if !file.is_file() {
                continue;
            }
            (file, path.clone(), true)
        } else if metadata.is_file() && path.extension().is_some_and(|extension| extension == "md")
        {
            (path.clone(), root.to_path_buf(), false)
        } else {
            continue;
        };
        match load_skill(&file, &directory, is_bundle, scope, max_file_bytes) {
            Ok(skill) => skills.push(skill),
            Err(error) => {
                tracing::warn!(
                    scope = %scope,
                    entry = ?file.file_name().and_then(|name| name.to_str()),
                    reason = error.reason(),
                    "skill skipped"
                );
            }
        }
    }
    skills
}

fn load_skill(
    file: &Path,
    directory: &Path,
    is_bundle: bool,
    scope: ExtensionScope,
    max_file_bytes: usize,
) -> Result<LoadedSkill, AssetError> {
    let frontmatter = read_frontmatter_file(file, max_file_bytes)?;
    // 缺省名称取决于资产的形式：bundle（`<name>/SKILL.md`）取所在目录的
    // 名字；单文件（`<name>.md`）取文件名去掉扩展名。形态由扫描阶段判定，
    // 不从文件名推断，原因同上。
    let fallback_name = if is_bundle {
        directory.file_name().or_else(|| file.file_stem())
    } else {
        file.file_stem().or_else(|| directory.file_name())
    }
    .and_then(|name| name.to_str())
    .unwrap_or_default();
    let name = frontmatter
        .text("name")
        .unwrap_or(fallback_name)
        .trim()
        .to_owned();
    validate_skill_name(&name)?;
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
    Ok(LoadedSkill {
        name,
        description,
        when_to_use: frontmatter
            .text("when_to_use")
            .or_else(|| frontmatter.text("when-to-use"))
            .map(str::to_owned),
        version: frontmatter.scalar("version"),
        scope,
        path: display_path(file),
        content,
        is_bundle,
        native_path: file.to_path_buf(),
    })
}

/// 删除一个文件或目录，返回是否真的删掉了东西。
///
/// 目标已经不存在时返回 `Ok(false)`：调用方据此区分“删掉了”和“本来就没有”，
/// 而不是把两者都报告成删除成功。
fn remove_any(target: &Path) -> std::io::Result<bool> {
    let metadata = match std::fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if metadata.is_dir() {
        std::fs::remove_dir_all(target)
    } else {
        std::fs::remove_file(target)
    }?;
    Ok(true)
}

/// 新建技能时写入的初始文件：只带名称和一行占位说明，正文留待补充。
fn empty_skill(name: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: Describe what this skill does.\n---\n\n\
         Replace this text with the instructions to follow when the skill is used.\n"
    )
}

fn first_line(content: &str) -> String {
    content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('#').trim().to_owned())
        .unwrap_or_default()
}

#[derive(Serialize, Deserialize)]
struct StateFile {
    version: u8,
    #[serde(default)]
    disabled: Vec<String>,
}

/// 读取已禁用技能的名称集合。
///
/// 只有状态文件确实不存在时才返回空集合。文件存在却读不出来，或者内容不是
/// 合法的状态文件，都返回错误：把这些情况当作空集合，会让此前禁用的技能
/// 在重启后悄悄恢复为启用。
fn read_disabled(path: Option<&Path>) -> Result<BTreeSet<String>, ExtensionError> {
    let Some(path) = path else {
        return Ok(BTreeSet::new());
    };
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => {
            // 状态文件只有一个，文件名足以识别；不记录它的目录，也不记录可能
            // 带有路径的系统错误文本，只记录错误类型。
            tracing::warn!(
                file = ?path.file_name().and_then(|name| name.to_str()),
                kind = ?error.kind(),
                "skill state unreadable"
            );
            return Err(ExtensionError::Unavailable(format!(
                "skill state file could not be read: {}",
                error.kind()
            )));
        }
    };
    match serde_json::from_str::<StateFile>(&raw) {
        Ok(state) if state.version == 1 => Ok(state
            .disabled
            .into_iter()
            .filter(|name| validate_skill_name(name).is_ok())
            .collect()),
        Ok(state) => {
            tracing::warn!(version = state.version, "skill state version unsupported");
            Err(ExtensionError::Unavailable(format!(
                "skill state file has unsupported version {}",
                state.version
            )))
        }
        Err(error) => {
            // 只记录 JSON 错误的类别，不记录路径；解析器的消息不包含文件内容。
            tracing::warn!(
                file = ?path.file_name().and_then(|name| name.to_str()),
                category = ?error.classify(),
                "skill state ignored"
            );
            Err(ExtensionError::Unavailable(
                "skill state file is not valid".to_owned(),
            ))
        }
    }
}

fn write_disabled(path: Option<&Path>, disabled: &BTreeSet<String>) -> Result<(), ExtensionError> {
    let Some(path) = path else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    }
    let state = StateFile {
        version: 1,
        disabled: disabled.iter().cloned().collect(),
    };
    let encoded = serde_json::to_vec(&state)
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, encoded)
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    // 直接用 rename 覆盖正式文件，不先删除旧文件。rename 在同一卷上是原子的，
    // 进程在替换前中断时，磁盘上留下的仍是上一次成功写入的状态；
    // 若先删后改名，中间中断会让 `read_disabled` 把缺失文件当作空集合，
    // 已禁用的技能会在重启后全部恢复。
    fs::rename(&temporary, path).map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    Ok(())
}
