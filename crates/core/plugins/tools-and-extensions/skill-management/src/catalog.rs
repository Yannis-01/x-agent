//! 技能注册表及其内置的文件系统 Provider。
//!
//! 这种拆分呼应参考 harness 的设计：Provider 只负责发现和加载
//! 候选项，注册表负责合并顺序、可见性和状态。其他插件可以通过
//! [`SkillCatalog::register_provider`] / `skill_command_contracts::SkillCatalogService::register_provider` 接入新来源。

use codeagent_extension_assets::{
    AssetError, CompatFlags, CompatKind, DEFAULT_MAX_FILE_BYTES, SkillFields, display_path,
    parse_skill_fields, read_frontmatter_file, validate_skill_name,
};
use serde::{Deserialize, Serialize};
use skill_command_contracts::SkillSettings;
use skill_command_contracts::{
    Caller, CompatSource, ExtensionError, ExtensionScope, SkillDefinition, SkillProvider,
    SkillState, SkillSummary, SourceScan,
};
use skill_command_contracts::{ExtensionProviderId, SkillCatalogBackend};
use skill_command_contracts::{FrontmatterHookRegistry, FrontmatterKind, frontmatter_hooks_of};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// 嵌套技能目录的最大深度。`a/b/SKILL.md` 的名称是 `a:b`。
const MAX_NAMESPACE_DEPTH: usize = 4;

/// 环境变量：扩展配置目录。其下的 `skills` 子目录是一个来源，优先级介于
/// 项目级和用户级之间。
pub const ADDITIONAL_ASSETS_DIR: &str = "CODEAGENT3_ADDITIONAL_ASSETS_DIR";

/// 组合根交给插件的配置。
#[derive(Clone, Debug)]
pub struct SkillConfig {
    /// 用户级技能目录，例如 `~/.cac/skills`。
    pub user_root: PathBuf,
    /// 没有给出工作目录时使用的项目级技能目录。
    pub project_root: PathBuf,
    /// 扩展配置目录下的技能目录；没有配置时为 `None`。
    pub additional_root: Option<PathBuf>,
    /// 可选的 JSON 状态文件，记录每个技能的可见性状态。
    pub state_path: Option<PathBuf>,
    /// 单个技能文件允许的最大字节数；超过的文件被忽略。
    pub max_file_bytes: usize,
    /// 模型所用工具的登记输入。给出时，插件在发布目录的同时把 `Skill` 工具，
    /// 以及开启技能搜索时的 `skill_search` 工具，登记到工具运行时；`None` 时
    /// 只提供目录。由组合根经 [`SkillConfig::with_tool`] 给出。
    pub tool: Option<crate::SkillToolConfig>,
    /// 命令目录的配置。给出时，插件在同一个插件里再创建并发布命令目录
    /// （`CommandCatalogService`），命令的接口、斜杠命令同步、`commands`
    /// 类型的重载和命令定义的钩子都随它提供；`None` 时只提供技能目录，这些
    /// 都不做。由组合根经 [`SkillConfig::with_commands`] 给出。
    pub commands: Option<crate::command::CommandConfig>,
}

impl SkillConfig {
    /// 本地服务的默认根目录：用户级 `<data_dir>/skills`，
    /// 以及进程工作目录下的项目级 `.cac/skills`。不登记模型所用的工具，
    /// 也不提供命令目录。
    pub fn for_data_dir(data_dir: &Path) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            user_root: data_dir.join("skills"),
            project_root: cwd.join(".cac").join("skills"),
            additional_root: additional_root(data_dir),
            state_path: Some(data_dir.join("extensions").join("skills.json")),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            tool: None,
            commands: None,
        }
    }

    /// 用用户级和项目级的技能目录创建配置，其余各项取默认值。不登记模型
    /// 所用的工具，也不提供命令目录。
    pub fn new(user_root: impl Into<PathBuf>, project_root: impl Into<PathBuf>) -> Self {
        Self {
            user_root: user_root.into(),
            project_root: project_root.into(),
            additional_root: None,
            state_path: None,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            tool: None,
            commands: None,
        }
    }

    /// 让插件在挂载时登记模型所用的 `Skill` 工具和 `skill_search` 工具。
    ///
    /// 登记需要工具运行时已发布：它没有挂载时目录照常工作，只是不登记
    /// 工具。`tool` 的权限 scope 由持有工具运行时授权范围（authority）的
    /// 组合根签发，见 [`crate::SkillToolConfig::from_authority`]。
    pub fn with_tool(mut self, tool: crate::SkillToolConfig) -> Self {
        self.tool = Some(tool);
        self
    }

    /// 让插件在挂载时同时提供命令目录：用 `commands` 创建并发布
    /// `CommandCatalogService`，命令的接口、斜杠命令同步、`commands` 类型的
    /// 重载和命令定义的钩子都由本插件完成；模型所用的两个工具直接使用这份
    /// 命令目录。
    pub fn with_commands(mut self, commands: crate::command::CommandConfig) -> Self {
        self.commands = Some(commands);
        self
    }
}

/// 扩展配置目录下的技能目录，来自环境变量 [`ADDITIONAL_ASSETS_DIR`]。
pub fn additional_root(data_dir: &Path) -> Option<PathBuf> {
    crate::env_access::ENVIRONMENT
        .var_os(ADDITIONAL_ASSETS_DIR)
        .map(PathBuf::from)
        .and_then(|directory| {
            codeagent_extension_assets::distinct_additional_assets_dir(&directory, data_dir)
        })
        .map(|directory| directory.join("skills"))
}

/// 面向单个来源的内置目录 Provider。它在每次查询时重新扫描，
/// 因此文件变化无需重新加载即可看到；目录足够小，这样做的
/// 开销可以忽略。它刻意不保存可见性状态：技能处于哪种状态
/// 只由注册表决定。
///
/// 每个 scope（`User`、`Project`、`Additional`）挂载一个 Provider；重名按
/// scope 裁决，因此这个 Provider 不需要知道其他 Provider 的存在。
pub struct FileSystemSkillProvider {
    root: PathBuf,
    scope: ExtensionScope,
    max_file_bytes: usize,
    /// 项目级来源的根目录随工作目录变化：`<工作目录>/.cac/skills`。
    /// 没有给出工作目录时使用 `root`。
    per_directory: bool,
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
    directory: PathBuf,
    /// 发现阶段判定出的资产形态：目录形式还是单文件形式。删除时据此
    /// 决定移除整个目录还是只移除一个文件，不再从文件名推断。
    is_bundle: bool,
    /// 资产在磁盘上的原生路径，仅供删除使用。
    ///
    /// `path` 是展示字符串，目录分隔符已被统一成正斜杠；在 Unix 上反斜杠
    /// 可以是文件名的一部分，所以不能拿 `path` 当文件路径用。
    native_path: PathBuf,
    fields: SkillFields,
}

impl FileSystemSkillProvider {
    /// 创建一个读取 `root` 目录的技能来源；`scope` 决定它在同名裁决中
    /// 的优先级。
    pub fn new(root: impl Into<PathBuf>, scope: ExtensionScope, max_file_bytes: usize) -> Self {
        Self {
            root: root.into(),
            scope,
            max_file_bytes,
            per_directory: false,
        }
    }

    /// 项目级来源：始终扫描 `root`，它是一个现成的技能目录。
    pub fn project(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::Project, DEFAULT_MAX_FILE_BYTES)
    }

    /// 随工作目录变化的项目级来源：扫描 `<工作目录>/.cac/skills`。没有给出
    /// 工作目录时扫描 `default_directory`，它应当是 `<目录>/.cac/skills`。
    pub fn project_under(default_directory: impl Into<PathBuf>) -> Self {
        Self {
            per_directory: true,
            ..Self::project(default_directory)
        }
    }

    /// 扩展配置目录下的来源。
    pub fn additional(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::Additional, DEFAULT_MAX_FILE_BYTES)
    }

    /// 便捷构造：使用默认文件大小上限的 user scope Provider。
    pub fn user(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::User, DEFAULT_MAX_FILE_BYTES)
    }

    fn scan(&self, directory: Option<&Path>) -> Vec<LoadedSkill> {
        self.scan_reporting(directory).0
    }

    /// 扫描这个来源，连同没能加载的候选文件一起返回。
    fn scan_reporting(&self, directory: Option<&Path>) -> Scan {
        let default_directory = self
            .root
            .parent()
            .and_then(Path::parent)
            .filter(|_| self.root.ends_with(".cac/skills"));
        let roots = match (
            self.per_directory,
            self.scope,
            directory.or(default_directory),
        ) {
            (true, ExtensionScope::Project, Some(start)) => {
                codeagent_extension_assets::discover_native_project_dirs(
                    start,
                    default_directory,
                    "skills",
                )
            }
            (true, ExtensionScope::Local, Some(start)) => vec![start.join(".cac/local/skills")],
            _ => vec![self.root.clone()],
        };
        let mut skills = Vec::new();
        let mut skipped = Vec::new();
        let mut names = BTreeSet::new();
        for root in roots
            .into_iter()
            .filter(|root| !root.as_os_str().is_empty())
        {
            let (found, failed) = self.scan_root(&root);
            skipped.extend(failed);
            skills.extend(
                found
                    .into_iter()
                    .filter(|skill| names.insert(skill.name.clone())),
            );
        }
        (skills, skipped)
    }

    fn scan_root(&self, root: &Path) -> Scan {
        let mut skills = Vec::new();
        let mut skipped = Vec::new();
        let mut visited = BTreeSet::new();
        walk(
            root,
            "",
            0,
            self.scope,
            self.max_file_bytes,
            &mut visited,
            &mut skills,
            &mut skipped,
        );
        (skills, skipped)
    }

    fn summary(skill: &LoadedSkill) -> SkillSummary {
        SkillSummary {
            name: skill.name.clone(),
            description: skill.description.clone(),
            when_to_use: skill.when_to_use.clone(),
            version: skill.version.clone(),
            scope: skill.scope,
            // 可见性属于注册表状态；Provider 始终把候选报告为启用，
            // 由注册表覆盖这个字段。
            state: SkillState::On,
            path: skill.path.clone(),
            is_bundle: skill.is_bundle,
            fields: skill.fields.clone(),
        }
    }

    fn definition(skill: LoadedSkill) -> SkillDefinition {
        SkillDefinition {
            summary: Self::summary(&skill),
            content: skill.content,
            directory: skill.directory,
        }
    }
}

impl SkillProvider for FileSystemSkillProvider {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(self.scan(None).iter().map(Self::summary).collect())
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(self.scan(directory).iter().map(Self::summary).collect())
    }

    fn rescan_at(&self, directory: Option<&Path>) -> Result<SourceScan, ExtensionError> {
        let (skills, skipped) = self.scan_reporting(directory);
        Ok(SourceScan {
            found: skills.into_iter().map(|skill| skill.name).collect(),
            skipped,
        })
    }

    /// 删除时使用发现阶段记录的原生路径。目录形式的技能连目录一起删除，
    /// 否则会留下一个空目录；单文件形式的技能只删除这一个文件。
    fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        self.remove_at(name, None)
    }

    fn remove_at(&self, name: &str, directory: Option<&Path>) -> Result<bool, ExtensionError> {
        // Do not delete an asset inherited from a parent or another checkout.
        let root = match (self.per_directory, self.scope, directory) {
            (true, ExtensionScope::Project, Some(directory)) => directory.join(".cac/skills"),
            (true, ExtensionScope::Local, Some(directory)) => directory.join(".cac/local/skills"),
            _ => self.root.clone(),
        };
        let skill = self
            .scan_root(&root)
            .0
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

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.get_at(name, None)
    }

    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.scan(directory)
            .into_iter()
            .find(|skill| skill.name == name)
            .map(Self::definition)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn scope(&self) -> ExtensionScope {
        self.scope
    }
}

/// Read-only compatibility provider. It checks its settings flag before path
/// discovery, so a disabled source performs no compatibility filesystem I/O.
struct CompatSkillProvider {
    default_directory: PathBuf,
    kind: CompatKind,
    source: CompatSource,
    flags: Arc<CompatFlags>,
    max_file_bytes: usize,
}

impl CompatSkillProvider {
    fn scan(&self, directory: Option<&Path>) -> Vec<LoadedSkill> {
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
            "skills",
        );
        let opencode_config_dir = (self.kind == CompatKind::OpenCode)
            .then(|| crate::env_access::ENVIRONMENT.var_os("OPENCODE_CONFIG_DIR"))
            .flatten()
            .map(PathBuf::from);
        roots.extend(codeagent_extension_assets::discover_user_compat_dirs(
            self.kind,
            "skills",
            opencode_config_dir.as_deref(),
        ));

        let scope = ExtensionScope::Compat(self.source);
        let mut found = Vec::new();
        let mut names = BTreeSet::new();
        let mut files_seen = BTreeSet::new();
        for root in roots {
            let mut in_root = BTreeMap::new();
            for file in compat_skill_files(&root, self.kind) {
                let identity = fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
                if !files_seen.insert(identity) {
                    continue;
                }
                let Some((path_name, is_bundle)) = compat_skill_name(&root, &file) else {
                    continue;
                };
                let directory = file.parent().unwrap_or(&root);
                let loaded = load_skill(
                    &file,
                    directory,
                    &path_name,
                    is_bundle,
                    scope,
                    self.max_file_bytes,
                )
                .and_then(|skill| self.convert(skill, &file));
                if let Ok(skill) = loaded {
                    // Within one compatibility root, later modified files replace an earlier
                    // declaration of the same frontmatter name. Across roots, first wins.
                    in_root.insert(skill.name.clone(), skill);
                }
            }
            for skill in in_root.into_values() {
                if names.insert(skill.name.clone()) {
                    found.push(skill);
                }
            }
        }
        found
    }

    fn convert(&self, mut skill: LoadedSkill, file: &Path) -> Result<LoadedSkill, AssetError> {
        if self.kind != CompatKind::OpenCode {
            return Ok(skill);
        }
        let frontmatter = read_frontmatter_file(file, self.max_file_bytes)?;
        if let Some(serde_yaml::Value::Mapping(tools)) = frontmatter.values.get("tools") {
            let mut allowed = Vec::new();
            let mut denied = Vec::new();
            for (name, enabled) in tools {
                let serde_yaml::Value::String(name) = name else {
                    continue;
                };
                let mapped = codeagent_extension_assets::map_tool_name(name.trim());
                if matches!(enabled, serde_yaml::Value::Bool(false)) {
                    denied.push(mapped);
                } else {
                    allowed.push(mapped);
                }
            }
            if allowed.is_empty() {
                allowed.push("*".to_owned());
            }
            skill.fields.policy.allowed_tools = allowed;
            skill.fields.policy.disallowed_tools.extend(denied);
        }
        Ok(skill)
    }
}

impl SkillProvider for CompatSkillProvider {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(self
            .scan(None)
            .iter()
            .map(FileSystemSkillProvider::summary)
            .collect())
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.scan(None)
            .into_iter()
            .find(|skill| skill.name == name)
            .map(FileSystemSkillProvider::definition)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(self
            .scan(directory)
            .iter()
            .map(FileSystemSkillProvider::summary)
            .collect())
    }

    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.scan(directory)
            .into_iter()
            .find(|skill| skill.name == name)
            .map(FileSystemSkillProvider::definition)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn scope(&self) -> ExtensionScope {
        ExtensionScope::Compat(self.source)
    }
}

struct RegisteredSkillProvider {
    id: ExtensionProviderId,
    provider: Arc<dyn SkillProvider>,
    scope: ExtensionScope,
    priority: u32,
}

/// 在锁内复制出来的一份 Provider 引用，按裁决顺序排列。
type ProviderRefs = Vec<(ExtensionProviderId, Arc<dyn SkillProvider>)>;

/// 状态与目录的写入资格，由同一把锁保护。
///
/// `retired` 与 `states` 放在一起，是为了让“撤销旧代次的写入资格”和旧代次
/// 正在进行的写入互斥：目录退役时，任何已经开始的写入都已经结束，之后
/// 开始的写入都会看到 `retired` 并被拒绝。
#[derive(Default)]
struct StateStore {
    states: BTreeMap<String, SkillState>,
    /// 来自配置文件的可见性覆盖（`skillOverrides`），优先于状态文件。
    overrides: BTreeMap<String, SkillState>,
    /// 这份目录所属的代次已经退役，不再允许它改写状态文件。
    ///
    /// 退役的目录仍可能被调用方持有的句柄引用。它的内存里是一份旧的状态；
    /// 如果还允许它写入，就会把新一代目录已经确认的状态整份覆盖掉。
    retired: bool,
}

impl StateStore {
    fn state_of(&self, name: &str) -> SkillState {
        self.overrides
            .get(name)
            .or_else(|| self.states.get(name))
            .copied()
            .unwrap_or(SkillState::On)
    }
}

/// 来自配置模块的设置。与可见性覆盖有关的部分保存在 [`StateStore`] 中。
struct SettingsState {
    /// 配置中始终常驻上下文的技能和命令（`alwaysResidentSkills`）。
    always_resident: Vec<String>,
    /// 是否启用技能搜索。设计的默认值是启用。
    search_enabled: bool,
    /// 由配置项 `skills.paths` 登记的额外来源，重新应用配置时先注销它们。
    path_providers: Vec<ExtensionProviderId>,
    /// 上一次算出的常驻名单和计算的时刻。
    resident: Option<(std::time::Instant, ResidentNames)>,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            always_resident: Vec::new(),
            search_enabled: true,
            path_providers: Vec::new(),
            resident: None,
        }
    }
}

/// 常驻上下文的技能和命令的名称。
type ResidentNames = std::collections::BTreeSet<String>;

/// 常驻名单重新计算的有效期。使用记录只在使用时追加，不需要每次请求都重新统计。
const RESIDENT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// 合并、可见性和状态的所有者。重名按 scope 裁决（取值大的 scope 胜出，
/// 见 [`ExtensionScope`]），再按 Provider 的 `priority()`，最后按注册顺序。
/// Provider 列表按该键排序，因此第一个认识某名称的 Provider 即为胜出者。
pub struct SkillCatalog {
    providers: Mutex<Vec<RegisteredSkillProvider>>,
    states: Mutex<StateStore>,
    settings: Mutex<SettingsState>,
    state_path: Option<PathBuf>,
    next_provider_id: AtomicU64,
    /// 技能文件头里的钩子的登记表，见 `skill_command_contracts::frontmatter_hooks`。
    frontmatter_hooks: FrontmatterHookRegistry,
    /// 已经激活的条件技能的名称。带 `paths` 的技能在被读写的文件匹配之后才可用，
    /// 激活之后一直可用，见 [`Self::activate_for_paths`]。
    activated: Mutex<BTreeSet<String>>,
    /// 带路径条件的技能的缓存，以及它读取的时间。每次工具调用都要判断是否需要
    /// 激活技能，而读取技能清单要扫描目录，所以隔一段时间才重新读取。
    conditional: Mutex<Option<(std::time::Instant, ConditionalSkills)>>,
}

/// 带路径条件的技能：名称和它的路径模式。
type ConditionalSkills = Vec<(String, Vec<String>)>;

/// 带路径条件的技能的缓存的有效期。
const CONDITIONAL_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

/// 还没有激活的条件技能被调用时的说明。
const NOT_ACTIVATED: &str = "it becomes available after a matching file is read or written";

impl SkillCatalog {
    /// 不带校验的构造函数：状态文件读不出来时按“没有任何技能被禁用”处理。
    /// 服务端启动请使用 [`Self::load`]，它会把读取失败当作错误。
    pub fn new(state_path: Option<PathBuf>) -> Self {
        // 先读状态文件再交出 `state_path`，否则同一个表达式里它会先被移动、再用到。
        let states = read_states(state_path.as_deref()).unwrap_or_default();
        Self::with_states(state_path, states)
    }

    /// 用一份已经读好的状态构造目录，不再读状态文件。
    fn with_states(state_path: Option<PathBuf>, states: BTreeMap<String, SkillState>) -> Self {
        Self {
            providers: Mutex::new(Vec::new()),
            states: Mutex::new(StateStore {
                states,
                overrides: BTreeMap::new(),
                retired: false,
            }),
            settings: Mutex::new(SettingsState::default()),
            state_path,
            next_provider_id: AtomicU64::new(1),
            frontmatter_hooks: FrontmatterHookRegistry::new(),
            activated: Mutex::new(BTreeSet::new()),
            conditional: Mutex::new(None),
        }
    }

    /// 技能是否带有路径条件：它的可用取决于用户有没有读写匹配的文件。
    fn is_conditional(skill: &SkillSummary) -> bool {
        !skill.fields.paths.is_empty()
    }

    /// 条件技能是否已经激活。
    fn is_activated(&self, name: &str) -> Result<bool, ExtensionError> {
        let activated = self
            .activated
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill activation lock is poisoned".into()))?;
        Ok(activated.contains(name))
    }

    /// 把一条文件路径整理成相对 `base` 的路径，供匹配使用。不在 `base` 之下的
    /// 路径原样返回。
    fn relative_to<'a>(path: &'a Path, base: &Path) -> &'a Path {
        path.strip_prefix(base).unwrap_or(path)
    }

    /// 读取还没有激活的条件技能及其路径模式。清单在有效期内只读取一次。
    fn pending_conditional(&self) -> Result<ConditionalSkills, ExtensionError> {
        if let Some((read_at, cached)) = self
            .conditional
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill activation lock is poisoned".into()))?
            .as_ref()
            && read_at.elapsed() < CONDITIONAL_CACHE_TTL
        {
            return Ok(cached.clone());
        }
        let pending: ConditionalSkills = self
            .snapshot(None)?
            .iter()
            .filter(|skill| Self::is_conditional(skill))
            .map(|skill| (skill.name.clone(), skill.fields.paths.clone()))
            .collect();
        *self.conditional.lock().map_err(|_| {
            ExtensionError::Unavailable("skill activation lock is poisoned".into())
        })? = Some((std::time::Instant::now(), pending.clone()));
        Ok(pending)
    }

    /// 一条路径是否匹配一组模式。模式是 `.gitignore` 的写法，相对于 `base`。
    fn matches_any(path: &Path, base: &Path, patterns: &[String]) -> bool {
        let mut builder = ignore::gitignore::GitignoreBuilder::new(base);
        for pattern in patterns {
            // 解析不了的模式在设计里已经被忽略；走到这里说明它只在运行时才暴露问题。
            if builder.add_line(None, pattern).is_err() {
                agent_telemetry::event!(Warn, "skill path pattern ignored");
                tracing::warn!(pattern = %pattern, "skill path pattern ignored");
                return false;
            }
        }
        let Ok(matcher) = builder.build() else {
            return false;
        };
        // 匹配库要求路径在基准目录之下。在基准目录之外时只按路径本身匹配，例如
        // 调用方给出的相对路径。
        if path.starts_with(base) {
            matcher
                .matched_path_or_any_parents(Self::relative_to(path, base), false)
                .is_ignore()
        } else {
            matcher.matched(path, false).is_ignore()
        }
    }

    /// 技能文件头里的钩子的登记表。插件在激活时用它的 `set_hook_lookup` 提供查找
    /// 钩子服务的方式。
    pub fn frontmatter_hooks(&self) -> &FrontmatterHookRegistry {
        &self.frontmatter_hooks
    }

    /// 这份目录是否已经退役。在与退役相同的锁内读取标记。
    fn is_retired(&self) -> Result<bool, ExtensionError> {
        let states = self
            .states
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        Ok(states.retired)
    }

    fn state_of(&self, name: &str) -> Result<SkillState, ExtensionError> {
        let states = self
            .states
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        Ok(states.state_of(name))
    }

    /// 便捷构造函数：为每个来源挂载一个文件系统 Provider。
    ///
    /// 先读取状态，读取失败就返回错误。状态文件存在却读不出来（被占用、
    /// 权限不足、内容损坏）时，如果按空集合继续，此前被用户禁用的技能会在
    /// 重启后全部恢复为启用，而用户对此毫不知情。这里宁可让启动明确失败。
    /// 只有状态文件确实不存在时才使用空集合。
    pub fn load(config: &SkillConfig) -> Result<Self, ExtensionError> {
        Self::load_with_compat(config, Arc::new(CompatFlags::default()))
    }

    /// 与 [`Self::load`] 相同，但使用给定的兼容标志，由它决定读入哪些兼容
    /// 来源的资产。
    pub fn load_with_compat(
        config: &SkillConfig,
        compat_flags: Arc<CompatFlags>,
    ) -> Result<Self, ExtensionError> {
        let states = read_states(config.state_path.as_deref())?;
        let catalog = Self::with_states(config.state_path.clone(), states);
        catalog.register_provider(Arc::new(FileSystemSkillProvider::new(
            &config.user_root,
            ExtensionScope::User,
            config.max_file_bytes,
        )));
        catalog.register_provider(Arc::new(FileSystemSkillProvider {
            root: config.project_root.clone(),
            scope: ExtensionScope::Project,
            max_file_bytes: config.max_file_bytes,
            per_directory: true,
        }));
        let local_root = config
            .project_root
            .parent()
            .and_then(Path::parent)
            .filter(|_| config.project_root.ends_with(".cac/skills"))
            .map(|directory| directory.join(".cac/local/skills"))
            .unwrap_or_default();
        catalog.register_provider(Arc::new(FileSystemSkillProvider {
            root: local_root,
            scope: ExtensionScope::Local,
            max_file_bytes: config.max_file_bytes,
            per_directory: true,
        }));
        if let Some(additional_root) = &config.additional_root {
            catalog.register_provider(Arc::new(FileSystemSkillProvider::additional(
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
            catalog.register_provider(Arc::new(CompatSkillProvider {
                default_directory: default_directory.clone(),
                kind,
                source,
                flags: compat_flags.clone(),
                max_file_bytes: config.max_file_bytes,
            }));
        }
        Ok(catalog)
    }

    /// 登记一个技能来源，返回它的登记编号；用 [`Self::unregister_provider`]
    /// 和这个编号可以注销它。
    pub fn register_provider(&self, provider: Arc<dyn SkillProvider>) -> ExtensionProviderId {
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

    /// 注销之前登记的技能来源。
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

    fn snapshot(&self, directory: Option<&Path>) -> Result<Vec<SkillSummary>, ExtensionError> {
        let providers = self.provider_snapshot()?;
        let mut merged = BTreeMap::new();
        for (id, provider) in &providers {
            match provider.list_at(directory) {
                Ok(skills) => {
                    for skill in skills {
                        // Provider 按最优优先排序；第一个声明者胜出。
                        merged.entry(skill.name.clone()).or_insert(skill);
                    }
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "skill provider skipped");
                    tracing::warn!(provider_id = id, error = %error, "skill provider skipped");
                }
            }
        }
        let states = self
            .states
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        let skills: Vec<_> = merged
            .into_values()
            .map(|mut skill| {
                skill.state = states.state_of(&skill.name);
                skill
            })
            .collect();
        drop(states);
        Ok(skills)
    }

    fn definition(
        &self,
        name: &str,
        scope: Option<ExtensionScope>,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        let providers = self.provider_snapshot()?;
        for (_, provider) in &providers {
            if scope.is_some_and(|scope| scope != provider.scope()) {
                continue;
            }
            match provider.get_at(name, directory) {
                Ok(mut definition) => {
                    definition.summary.state = self.state_of(name)?;
                    return Ok(definition);
                }
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }
}

impl SkillCatalogBackend for SkillCatalog {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.snapshot(None)
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.snapshot(directory)
    }

    /// 给斜杠命令、给模型的清单和技能搜索使用的清单：不含还没有激活的条件技能。
    fn list_available_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<SkillSummary>, ExtensionError> {
        let mut available = Vec::new();
        for skill in self.snapshot(directory)? {
            if Self::is_conditional(&skill) && !self.is_activated(&skill.name)? {
                continue;
            }
            available.push(skill);
        }
        Ok(available)
    }

    /// 还没有激活的条件技能不能被任何调用方加载。
    fn check_available(&self, definition: &SkillDefinition) -> Result<(), ExtensionError> {
        let name = &definition.summary.name;
        if Self::is_conditional(&definition.summary) && !self.is_activated(name)? {
            return Err(ExtensionError::NotInvocable(name.clone(), NOT_ACTIVATED));
        }
        Ok(())
    }

    /// 文件路径匹配条件技能的 `paths` 时激活它。激活是永久的。
    fn activate_for_paths(
        &self,
        paths: &[PathBuf],
        directory: Option<&Path>,
    ) -> Result<Vec<String>, ExtensionError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let pending = self.pending_conditional()?;
        // 清单是缓存，可能还留着刚刚激活的技能。
        let pending: ConditionalSkills = pending
            .into_iter()
            .filter(|(name, _)| !self.is_activated(name).unwrap_or(true))
            .collect();
        if pending.is_empty() {
            return Ok(Vec::new());
        }
        let base = match directory {
            Some(directory) => directory.to_path_buf(),
            None => std::env::current_dir().unwrap_or_default(),
        };
        let activated: Vec<String> = pending
            .into_iter()
            .filter(|(_, patterns)| {
                paths
                    .iter()
                    .any(|path| Self::matches_any(path, &base, patterns))
            })
            .map(|(name, _)| name)
            .collect();
        if !activated.is_empty() {
            self.activated
                .lock()
                .map_err(|_| {
                    ExtensionError::Unavailable("skill activation lock is poisoned".into())
                })?
                .extend(activated.iter().cloned());
        }
        Ok(activated)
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
                    agent_telemetry::event!(Warn, "skill provider skipped");
                    tracing::warn!(provider_id = id, error = %error, "skill provider skipped");
                    skipped.push((format!("{} source", provider.scope()), error.to_string()));
                }
            }
        }
        Ok(SourceScan {
            found: merged.into_iter().collect(),
            skipped,
        })
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.definition(name, None, None)
    }

    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.definition(name, None, directory)
    }

    fn get_in_scope(
        &self,
        name: &str,
        scope: ExtensionScope,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.definition(name, Some(scope), None)
    }

    /// 加载之后，把技能文件头里的钩子登记到会话上。登记失败不影响加载。
    fn load_for_session(
        &self,
        name: &str,
        caller: Caller,
        directory: Option<&Path>,
        session_id: Option<&str>,
    ) -> Result<SkillDefinition, ExtensionError> {
        let definition = self.load_for(name, caller, directory)?;
        if let Some(session_id) = session_id
            && let Some(hooks) = frontmatter_hooks_of(
                FrontmatterKind::Skill,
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

    fn get_in_scope_at(
        &self,
        name: &str,
        scope: ExtensionScope,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.definition(name, Some(scope), directory)
    }

    fn remove_in_scope(&self, name: &str, scope: ExtensionScope) -> Result<bool, ExtensionError> {
        self.remove_in_scope_at(name, scope, None)
    }

    fn remove_in_scope_at(
        &self,
        name: &str,
        scope: ExtensionScope,
        directory: Option<&Path>,
    ) -> Result<bool, ExtensionError> {
        // 由插件、内置或外部工具维护的来源不能删除：删除会改动别人维护的文件。
        if !scope.is_removable() {
            return Err(ExtensionError::Unsupported(format!(
                "assets from {} cannot be removed",
                scope
            )));
        }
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
            match provider.get_at(name, directory) {
                Ok(_) => return provider.remove_at(name, directory),
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }

    fn load(&self, name: &str) -> Result<String, ExtensionError> {
        if self.state_of(name)? == SkillState::Off {
            return Err(ExtensionError::Disabled(name.to_owned()));
        }
        Ok(self.definition(name, None, None)?.content)
    }

    fn set_enabled(&self, name: &str, enabled: bool) -> Result<SkillSummary, ExtensionError> {
        self.set_state(
            name,
            if enabled {
                SkillState::On
            } else {
                SkillState::Off
            },
        )
    }

    fn set_state(&self, name: &str, state: SkillState) -> Result<SkillSummary, ExtensionError> {
        self.set_state_at(name, state, None)
    }

    fn set_state_at(
        &self,
        name: &str,
        state: SkillState,
        directory: Option<&Path>,
    ) -> Result<SkillSummary, ExtensionError> {
        // 在持久化状态之前，先确认该名称当前可解析，并保留这次查到的摘要。
        let mut summary = self.definition(name, None, directory)?.summary;
        if summary.scope.is_state_locked() {
            return Err(ExtensionError::Locked(name.to_owned()));
        }
        let mut states = self
            .states
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        // 退役的目录不再有写入资格。它的内存里是一份旧的状态，写回去会把
        // 新一代目录已经确认的状态整份覆盖掉。检查与写入在同一把锁内，所以
        // 它和“退役”是互斥的：退役之后开始的写入一定看得到 `retired`。
        if states.retired {
            return Err(ExtensionError::Unavailable(
                "skill catalogue is retired".to_owned(),
            ));
        }
        let previous = states.states.clone();
        if state == SkillState::On {
            states.states.remove(name);
        } else {
            states.states.insert(name.to_owned(), state);
        }
        if let Err(error) = write_states(self.state_path.as_deref(), &states.states) {
            states.states = previous;
            return Err(error);
        }
        drop(states);
        // 回执使用首次查到的摘要和本次提交的状态，不再重新查找：文件型来源
        // 每次查询都重新扫描目录，资产在落盘之后、复查之前消失的话，重新查找
        // 会返回 NotFound，而磁盘上的状态其实已经改变。
        summary.state = state;
        Ok(summary)
    }

    fn register_provider(&self, provider: Arc<dyn SkillProvider>) -> ExtensionProviderId {
        SkillCatalog::register_provider(self, provider)
    }

    fn unregister_provider(&self, id: ExtensionProviderId) {
        SkillCatalog::unregister_provider(self, id);
    }

    fn retire(&self) {
        // 在与写入相同的锁内撤销写入资格。取得这把锁时，任何已经开始的
        // 写入都已经结束；之后开始的写入会看到标记并被拒绝。
        if let Ok(mut states) = self.states.lock() {
            states.retired = true;
        }
    }

    fn apply_settings(&self, settings: &SkillSettings) -> Result<(), ExtensionError> {
        SkillCatalog::apply_settings(self, settings)
    }

    fn resident_names(&self, candidates: &[String]) -> Result<ResidentNames, ExtensionError> {
        SkillCatalog::resident_names(self, candidates)
    }

    fn skill_search_enabled(&self) -> bool {
        SkillCatalog::skill_search_enabled(self)
    }
}

impl SkillCatalog {
    /// 应用从配置模块读到的设置。
    ///
    /// - 可见性覆盖优先于状态文件中保存的状态；
    /// - `skills.paths` 中的每个目录成为一个扩展配置目录的来源，重新应用时
    ///   先注销上一轮登记的来源；
    /// - 始终常驻的名单和技能搜索的开关供上下文插件读取。
    pub fn apply_settings(&self, settings: &SkillSettings) -> Result<(), ExtensionError> {
        let mut states = self
            .states
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        states.overrides = settings.overrides.clone();
        drop(states);

        let mut current = self
            .settings
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill settings lock is poisoned".into()))?;
        current.always_resident = settings.always_resident.clone();
        current.search_enabled = settings.search_enabled;
        current.resident = None;
        for id in current.path_providers.drain(..) {
            SkillCatalog::unregister_provider(self, id);
        }
        for path in settings.skill_paths.iter().filter(|path| !path.is_empty()) {
            let provider = Arc::new(FileSystemSkillProvider::additional(path));
            current
                .path_providers
                .push(SkillCatalog::register_provider(self, provider));
        }
        Ok(())
    }

    /// 是否启用了技能搜索工具。
    pub fn skill_search_enabled(&self) -> bool {
        self.settings
            .lock()
            .map(|settings| settings.search_enabled)
            .unwrap_or(true)
    }

    /// 从模型可见的全部技能和命令中选出常驻上下文的那些。
    ///
    /// 配置中始终常驻的名称一定在其中。其余的按使用记录评分：得分是
    /// `0.6 × log2(使用次数 + 1) + 0.4 × 0.5^(距上次使用的天数 / 7)`，取得分
    /// 最高的至多 30 项；得分相同按名称排序。
    ///
    /// 评分要用到使用记录，它由技能管理插件启动时装入的存储提供（见
    /// `usage_store` 模块）。结果缓存一分钟，配置变化时立即失效。没有存储或
    /// 记录还读不出来时，按“从未使用”评分。
    pub fn resident_names(&self, candidates: &[String]) -> Result<ResidentNames, ExtensionError> {
        let current = self
            .settings
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill settings lock is poisoned".into()))?;
        if let Some((computed_at, names)) = &current.resident
            && computed_at.elapsed() < RESIDENT_CACHE_TTL
        {
            return Ok(names.clone());
        }
        let always_resident = current.always_resident.clone();
        drop(current);

        let stats = codeagent_extension_assets::usage::usage_stats();
        let names = codeagent_extension_assets::usage::resident_names(
            candidates,
            &stats,
            &always_resident,
            codeagent_extension_assets::usage::unix_now(),
            codeagent_extension_assets::usage::RESIDENT_LIMIT,
        );

        let mut current = self
            .settings
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill settings lock is poisoned".into()))?;
        current.resident = Some((std::time::Instant::now(), names.clone()));
        Ok(names)
    }
}

/// 扫描一个来源得到的结果：加载成功的技能，以及没能加载的候选文件。
type Scan = (Vec<LoadedSkill>, Vec<(String, String)>);

fn compat_skill_files(root: &Path, kind: CompatKind) -> Vec<PathBuf> {
    fn collect(
        directory: &Path,
        depth: usize,
        follow_symlinks: bool,
        files: &mut Vec<PathBuf>,
        visited: &mut BTreeSet<PathBuf>,
    ) {
        if depth > 16 {
            return;
        }
        let identity = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
        if !visited.insert(identity) {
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
            let name = path.file_name().and_then(|name| name.to_str());
            if matches!(name, Some(".git" | "node_modules")) {
                continue;
            }
            let Ok(link_metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            let metadata = if link_metadata.file_type().is_symlink() {
                if !follow_symlinks {
                    continue;
                }
                let Ok(metadata) = fs::metadata(&path) else {
                    continue;
                };
                metadata
            } else {
                link_metadata
            };
            let file_type = metadata.file_type();
            if file_type.is_dir() {
                collect(&path, depth + 1, follow_symlinks, files, visited);
            } else if file_type.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            {
                files.push(path);
            }
        }
    }

    let mut files = Vec::new();
    collect(
        root,
        0,
        kind != CompatKind::OpenCode,
        &mut files,
        &mut BTreeSet::new(),
    );
    files.sort_by(|left, right| {
        let modified = |path: &Path| fs::metadata(path).and_then(|value| value.modified()).ok();
        modified(left)
            .cmp(&modified(right))
            .then_with(|| left.cmp(right))
    });
    if kind != CompatKind::OpenCode {
        files.retain(|file| {
            file.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
        });
        return files;
    }
    retain_first_skill_bundle_per_directory(&mut files);
    files
}

fn retain_first_skill_bundle_per_directory(files: &mut Vec<PathBuf>) {
    let mut selected_bundles = BTreeMap::new();
    for file in files.iter().filter(|file| {
        file.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
    }) {
        if let Some(parent) = file.parent() {
            selected_bundles
                .entry(parent.to_path_buf())
                .or_insert_with(|| file.clone());
        }
    }
    files.retain(|file| {
        match file
            .parent()
            .and_then(|parent| selected_bundles.get(parent))
        {
            Some(selected) => file == selected,
            None => true,
        }
    });
}

fn compat_skill_name(root: &Path, file: &Path) -> Option<(String, bool)> {
    let relative = file.strip_prefix(root).ok()?;
    let is_bundle = file
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"));
    let path = if is_bundle {
        relative.parent()?
    } else {
        relative
    };
    let mut parts: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => part.to_str().map(str::to_owned),
            _ => None,
        })
        .collect();
    if !is_bundle {
        let file = parts.pop()?;
        let stem = Path::new(&file).file_stem()?.to_str()?.to_owned();
        parts.push(stem);
    }
    (!parts.is_empty()).then(|| (parts.join(":"), is_bundle))
}

/// 扫描一个目录。直接含有 `SKILL.md` 的子目录是一个目录形式的技能；不含有
/// `SKILL.md` 的子目录可能是命名空间，继续向下一层寻找，目录的层级用 `:`
/// 连接成为技能的名称。没能加载的候选文件记入 `skipped`：名称是技能的
/// 名称，另附原因。
fn walk(
    directory: &Path,
    namespace: &str,
    depth: usize,
    scope: ExtensionScope,
    max_file_bytes: usize,
    visited: &mut BTreeSet<PathBuf>,
    skills: &mut Vec<LoadedSkill>,
    skipped: &mut Vec<(String, String)>,
) {
    if depth > MAX_NAMESPACE_DEPTH {
        return;
    }
    let identity = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    if !visited.insert(identity) {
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
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                // 不记录完整路径：它包含用户主目录或项目位置。作用域加上条目名
                // 足以定位是哪一项出了问题。
                agent_telemetry::event!(Warn, "skill entry skipped");
                tracing::warn!(
                    scope = %scope,
                    entry = ?path.file_name().and_then(|name| name.to_str()),
                    error = %error,
                    "skill entry skipped"
                );
                continue;
            }
        };
        // 形态在这里由文件系统判定（目录还是普通文件），并显式传给加载器。
        // 下游一律使用这个判定，不再从文件名推断：根目录下直接放置的
        // `SKILL.md` 是单文件技能，按文件名推断会把它当成目录形式的技能。
        if metadata.is_dir() {
            let file = path.join("SKILL.md");
            let Some(segment) = directory_name(&path) else {
                continue;
            };
            let name = if namespace.is_empty() {
                segment.clone()
            } else {
                format!("{namespace}:{segment}")
            };
            if file.is_file() {
                let identity = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if !visited.insert(identity) {
                    continue;
                }
                match load_skill(&file, &path, &name, true, scope, max_file_bytes) {
                    Ok(skill) => skills.push(skill),
                    Err(error) => skip(&file, &name, error, skipped),
                }
                continue;
            }
            // 目录下没有技能主文件：把它当作命名空间，向下一层寻找。
            walk(
                &path,
                &name,
                depth + 1,
                scope,
                max_file_bytes,
                visited,
                skills,
                skipped,
            );
            continue;
        }
        let is_markdown = path.extension().is_some_and(|extension| extension == "md");
        if !metadata.is_file() || !is_markdown {
            continue;
        }
        let identity = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !visited.insert(identity) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let name = if namespace.is_empty() {
            stem.to_owned()
        } else {
            format!("{namespace}:{stem}")
        };
        match load_skill(&path, directory, &name, false, scope, max_file_bytes) {
            Ok(skill) => skills.push(skill),
            Err(error) => skip(&path, &name, error, skipped),
        }
    }
}

/// 一个候选文件没能加载：写一条日志，并记入本次扫描的失败项。
fn skip(file: &Path, name: &str, error: AssetError, skipped: &mut Vec<(String, String)>) {
    let reason = error.reason();
    report_skipped(file, name, error);
    skipped.push((name.to_owned(), reason.to_owned()));
}

fn directory_name(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

fn report_skipped(file: &Path, name: &str, error: AssetError) {
    agent_telemetry::event!(Warn, "skill skipped");
    tracing::warn!(
        entry = ?file.file_name().and_then(|name| name.to_str()),
        name = %name,
        reason = error.reason(),
        "skill skipped"
    );
}

fn load_skill(
    file: &Path,
    directory: &Path,
    path_name: &str,
    is_bundle: bool,
    scope: ExtensionScope,
    max_file_bytes: usize,
) -> Result<LoadedSkill, AssetError> {
    let frontmatter = read_frontmatter_file(file, max_file_bytes)?;
    // 目录形式的技能在子目录中时，名称来自目录的层级；顶层的技能可以使用
    // frontmatter 中的 `name` 覆盖由路径得到的名称。
    let name = if is_bundle && path_name.contains(':') {
        path_name.to_owned()
    } else {
        frontmatter
            .text("name")
            .unwrap_or(path_name)
            .trim()
            .to_owned()
    };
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
    let (fields, report) = parse_skill_fields(&frontmatter);
    for issue in &report.issues {
        agent_telemetry::event!(Warn, "skill field ignored");
        tracing::warn!(
            scope = %scope,
            name = %name,
            field = %issue.field,
            line = issue.line,
            "skill field ignored"
        );
    }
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
        directory: directory.to_path_buf(),
        is_bundle,
        native_path: file.to_path_buf(),
        fields,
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

fn first_line(content: &str) -> String {
    content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('#').trim().to_owned())
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "../tests/unit/catalog/tests.rs"]
mod tests;

#[derive(Serialize, Deserialize)]
struct StateFile {
    version: u8,
    /// 第 1 版的状态文件只记录被禁用的技能。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    disabled: Vec<String>,
    /// 第 2 版起记录每个技能的可见性状态；没有记录的技能处于 `on`。
    #[serde(default)]
    states: BTreeMap<String, SkillState>,
}

/// 读取技能的可见性状态。
///
/// 只有状态文件确实不存在时才返回空集合。文件存在却读不出来，或者内容不是
/// 合法的状态文件，都返回错误：把这些情况当作空集合，会让此前禁用的技能
/// 在重启后悄悄恢复为启用。
fn read_states(path: Option<&Path>) -> Result<BTreeMap<String, SkillState>, ExtensionError> {
    let Some(path) = path else {
        return Ok(BTreeMap::new());
    };
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => {
            // 状态文件只有一个，文件名足以识别；不记录它的目录，也不记录可能
            // 带有路径的系统错误文本，只记录错误类型。
            agent_telemetry::event!(Warn, "skill state unreadable");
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
            .map(|name| (name, SkillState::Off))
            .collect()),
        Ok(state) if state.version == 2 => Ok(state
            .states
            .into_iter()
            .filter(|(name, _)| validate_skill_name(name).is_ok())
            .filter(|(_, state)| *state != SkillState::On)
            .collect()),
        Ok(state) => {
            agent_telemetry::event!(Warn, "skill state version unsupported");
            tracing::warn!(version = state.version, "skill state version unsupported");
            Err(ExtensionError::Unavailable(format!(
                "skill state file has unsupported version {}",
                state.version
            )))
        }
        Err(error) => {
            // 只记录 JSON 错误的类别，不记录路径；解析器的消息不包含文件内容。
            agent_telemetry::event!(Warn, "skill state ignored");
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

fn write_states(
    path: Option<&Path>,
    states: &BTreeMap<String, SkillState>,
) -> Result<(), ExtensionError> {
    let Some(path) = path else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    }
    let state = StateFile {
        version: 2,
        disabled: Vec::new(),
        states: states.clone(),
    };
    let encoded = serde_json::to_vec(&state)
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, encoded)
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    // 直接用 rename 覆盖正式文件，不先删除旧文件。rename 在同一卷上是原子的，
    // 进程在替换前中断时，磁盘上留下的仍是上一次成功写入的状态；
    // 若先删后改名，中间中断会让 `read_states` 把缺失文件当作空集合，
    // 已禁用的技能会在重启后全部恢复。
    fs::rename(&temporary, path).map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    Ok(())
}
