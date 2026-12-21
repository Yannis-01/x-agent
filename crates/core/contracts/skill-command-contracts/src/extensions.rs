//! 文件型 Agent 扩展（技能与提示词命令）。
//!
//! 这里只放不依赖文件系统或 Cordis 的数据类型，因此每一层都可以使用它们。
//! 文件头中调用策略字段的解析在 `codeagent-extension-assets` 中完成，这里
//! 重新导出解析的结果类型，使用方不必再直接依赖它。

pub use codeagent_extension_assets::{CommandFields, Policy, RunContext, Shell, SkillFields};

/// 外部工具目录的兼容来源。
///
/// 同名的资产来自多个兼容来源时，排列顺序就是优先级从低到高：OpenCode
/// 高于 Claude，Claude 高于 agents。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum CompatSource {
    /// 按工具的通用约定放置的目录（`agents`）。
    Agents,
    /// Claude Code 的目录。
    Claude,
    /// OpenCode 的目录。
    OpenCode,
}

impl CompatSource {
    /// 目录的名称，也是接口和日志中标识这个来源的写法。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Claude => "claude",
            Self::OpenCode => "opencode",
        }
    }
}

/// 插件被安装在哪一层。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum PluginScope {
    /// 安装在项目本地目录 `<项目>/.cac/local` 的插件。
    Local,
    /// 安装在项目目录的插件。
    Project,
    /// 安装在用户目录的插件。
    User,
}

/// 资产的来源。它同时决定同名时谁胜出：**枚举的排列顺序就是优先级从低到高**，
/// 所以比较两个作用域时取值大的那个胜出。设计中的优先级从高到低是：
/// 内置、插件携带、项目级、扩展配置目录、用户级、项目本地、兼容目录。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ExtensionScope {
    /// 来自外部工具的目录，只读。
    Compat(CompatSource),
    /// 项目本地目录 `<项目>/.cac/local`，不提交到版本库。
    Local,
    /// 用户级目录 `~/.cac`。
    User,
    /// 扩展配置目录，优先级介于项目级和用户级之间。
    Additional,
    /// 项目级目录 `<项目>/.cac`。
    Project,
    /// 插件携带的资产，名称带有插件的命名空间。
    Plugin(PluginScope),
    /// 随程序发布的内置资产。
    Builtin,
}

impl ExtensionScope {
    /// 来源的标识，与接口返回的 `scope` 字段一致。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compat(CompatSource::Agents) => "agents",
            Self::Compat(CompatSource::Claude) => "claude",
            Self::Compat(CompatSource::OpenCode) => "opencode",
            Self::Local => "local",
            Self::User => "user",
            Self::Additional => "additional",
            Self::Project => "project",
            Self::Plugin(PluginScope::Local) => "localPlugin",
            Self::Plugin(PluginScope::Project) => "projectPlugin",
            Self::Plugin(PluginScope::User) => "userPlugin",
            Self::Builtin => "builtin",
        }
    }

    /// 来自外部工具的目录。
    pub fn is_compat(self) -> bool {
        matches!(self, Self::Compat(_))
    }

    /// 由插件携带。
    pub fn is_plugin(self) -> bool {
        matches!(self, Self::Plugin(_))
    }

    /// 用户不能通过管理接口删除这个来源的资产：删除会改动别人维护的文件。
    pub fn is_removable(self) -> bool {
        matches!(
            self,
            Self::User | Self::Project | Self::Additional | Self::Local
        )
    }

    /// 这个来源的资产由插件维护，启用状态和可见性是锁定的。
    pub fn is_state_locked(self) -> bool {
        self.is_plugin()
    }
}

impl std::fmt::Display for ExtensionScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 技能的可见性状态。它决定模型和用户各自能否看到并调用这个技能。
///
/// 序列化时的取值是 `on`、`name-only`、`user-only`、`off`。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkillState {
    /// 完全启用：出现在给模型的清单中，名称和描述都显示，用户也可以调用。
    On,
    /// 只显示名称：出现在给模型的清单中，但只列出名称，用户也可以调用。
    NameOnly,
    /// 只限用户：不出现在给模型的清单中，模型不能通过 Skill 工具调用，用户可以调用。
    UserOnly,
    /// 完全禁用：任何一方都不能调用。
    Off,
}

impl SkillState {
    /// 状态的标识：`on`、`name-only`、`user-only` 或 `off`。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::NameOnly => "name-only",
            Self::UserOnly => "user-only",
            Self::Off => "off",
        }
    }

    /// 由标识得到状态。不是上述四种写法时返回 `None`。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "on" => Some(Self::On),
            "name-only" => Some(Self::NameOnly),
            "user-only" => Some(Self::UserOnly),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// 用户能否通过 `/名称` 调用。
    pub fn callable_by_user(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// 模型能否通过 Skill 工具调用。`UserOnly` 的技能对模型完全不可用。
    pub fn callable_by_model(self) -> bool {
        matches!(self, Self::On | Self::NameOnly)
    }

    /// 是否出现在给模型的清单中。
    pub fn listed_for_model(self) -> bool {
        matches!(self, Self::On | Self::NameOnly)
    }

    /// 清单中是否只显示名称。
    pub fn name_only(self) -> bool {
        matches!(self, Self::NameOnly)
    }

    /// 状态的循环顺序：`On` → `NameOnly` → `UserOnly` → `Off` → `On`。
    pub fn next(self) -> Self {
        match self {
            Self::On => Self::NameOnly,
            Self::NameOnly => Self::UserOnly,
            Self::UserOnly => Self::Off,
            Self::Off => Self::On,
        }
    }
}

/// 调用技能或命令的一方。可见性规则对两者的约束不同。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Caller {
    /// 用户通过 `/名称` 调用。
    User,
    /// 模型通过 Skill 工具调用。
    Model,
}

impl Caller {
    /// 调用方的标识：`user` 或 `model`，用在错误信息中。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Model => "model",
        }
    }
}

/// 一个技能的概要：清单、详情接口和模型看到的清单都用它。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillSummary {
    /// 技能的名称，用户和模型都用它调用。
    pub name: String,
    /// 文件头中的描述。
    pub description: String,
    /// 来自 `when_to_use` / `when-to-use` 的可选路由提示。
    pub when_to_use: Option<String>,
    /// 来自 frontmatter 的可选版本号。
    pub version: Option<String>,
    /// 技能来自哪一层。
    pub scope: ExtensionScope,
    /// 当前的可见性状态。
    pub state: SkillState,
    /// 给人看的文件位置。其中的目录分隔符已统一成正斜杠，不能当作路径
    /// 使用；需要真实路径时用 [`SkillDefinition::directory`]。
    pub path: String,
    /// 技能是否为目录形式（`<name>/SKILL.md`）。删除时据此决定移除整个
    /// 目录还是只移除 `path` 这一个文件。不能从文件名推断：根目录下直接
    /// 放置的 `SKILL.md` 是单文件技能，按文件名推断会把它的父目录——也就是
    /// 整个技能根目录——删掉。仅内部使用，不进入对外的响应。
    pub is_bundle: bool,
    /// 文件头中的调用策略字段。
    pub fields: SkillFields,
}

impl SkillSummary {
    /// 技能是否可用。只有 `Off` 状态的技能不可用。
    pub fn enabled(&self) -> bool {
        self.state != SkillState::Off
    }

    /// 用户能否通过 `/名称` 调用：状态允许，并且文件头没有关闭用户调用。
    pub fn invocable_by_user(&self) -> bool {
        self.state.callable_by_user() && self.fields.policy.user_invocable
    }

    /// 模型能否通过 Skill 工具调用：状态允许（`user-only` 的技能不允许），并且
    /// 文件头没有用 `disable-model-execution` 关闭模型的调用。
    ///
    /// 它与 [`SkillSummary::listed_for_model`] 是两个独立的开关：模型看不到的
    /// 技能仍然可以调用，只是要先通过技能搜索找到它。
    pub fn invocable_by_model(&self) -> bool {
        self.state.callable_by_model() && !self.fields.policy.disable_model_execution
    }

    /// 是否出现在注入上下文的清单中：状态允许，并且文件头没有用
    /// `disable-model-invocation` 让它对模型不可见。技能搜索开启时，清单还
    /// 只包含常驻的技能，见 `extension-context`。
    pub fn listed_for_model(&self) -> bool {
        self.state.listed_for_model() && !self.fields.policy.disable_model_invocation
    }
}

/// 一个技能的完整内容：概要加上正文。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillDefinition {
    /// 技能的概要。
    pub summary: SkillSummary,
    /// 正文的原文。
    pub content: String,
    /// 技能文件所在目录的真实路径，供 `${CODEAGENT3_SKILL_DIR}` 使用。它与
    /// `summary.path` 不同：后者是给人看的展示字符串，不能当作路径使用。
    pub directory: std::path::PathBuf,
}

/// 一个命令的概要：清单、详情接口和模型看到的清单都用它。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandSummary {
    /// 命令的名称，用户和模型都用它调用。
    pub name: String,
    /// 文件头中的描述。
    pub description: String,
    /// 命令来自哪一层。
    pub scope: ExtensionScope,
    /// 给人看的文件位置。其中的目录分隔符已统一成正斜杠，不能当作路径
    /// 使用；需要真实路径时用 [`CommandDefinition::directory`]。
    pub path: String,
    /// 文件头中的调用策略字段。
    pub fields: CommandFields,
}

impl CommandSummary {
    /// 用户能否通过 `/名称` 调用：文件头没有关闭用户调用，也没有把它从
    /// 斜杠命令中隐藏。
    pub fn invocable_by_user(&self) -> bool {
        self.fields.policy.user_invocable && !self.fields.hide_from_slash_command_tool
    }

    /// 模型能否通过 Skill 工具调用：没有从斜杠命令工具中隐藏，也没有用
    /// `disable-model-execution` 关闭模型的调用。见
    /// [`SkillSummary::invocable_by_model`]。
    pub fn invocable_by_model(&self) -> bool {
        !self.fields.hide_from_slash_command_tool && !self.fields.policy.disable_model_execution
    }

    /// 是否出现在注入上下文的清单中。
    pub fn listed_for_model(&self) -> bool {
        !self.fields.policy.disable_model_invocation && !self.fields.hide_from_slash_command_tool
    }
}

/// 一个命令的完整内容：概要加上正文。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandDefinition {
    /// 命令的概要。
    pub summary: CommandSummary,
    /// 正文的原文。
    pub content: String,
    /// 命令文件所在目录的真实路径，供 `${CODEAGENT3_SKILL_DIR}` 使用。
    pub directory: std::path::PathBuf,
}

/// 一次重新扫描的结果：这个来源发现了哪些资产，以及有哪些候选文件没能
/// 加载。
///
/// 供 `server.reload` 一类的显式重载汇报结果使用。文件型来源每次查询都
/// 重新扫描，重载对它们的意义就是立即再扫一遍并把结果报告出来。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceScan {
    /// 发现的资产的名称，按发现的顺序排列。目录汇总多个来源时按名称去重。
    pub found: Vec<String>,
    /// 没能加载的候选文件：条目的名称和原因。名称是文件或目录自己的名字，
    /// 不含它所在的路径。
    pub skipped: Vec<(String, String)>,
}

/// 技能候选的一个来源。Provider 只负责发现和加载；合并、可见性和查找由
/// 注册表负责。
///
/// `scope()` 和 `priority()` 决定多个 Provider 之间的同名裁决：先比 scope
/// （取值大的胜出），再比 priority，最后按注册顺序。
///
/// 以 `_at` 结尾的方法带有一个工作目录参数：项目级的资产随工作目录变化，
/// 来源用它确定去哪里扫描。`None` 表示进程的当前工作目录。它们都有默认
/// 实现，转调不带目录的方法，不区分目录的来源无需改动。
pub trait SkillProvider: Send + Sync + 'static {
    /// 列出这个来源提供的全部技能。
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError>;
    /// 按名称取出一个技能的完整内容；没有这个技能时返回
    /// [`ExtensionError::NotFound`]。
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError>;
    /// 同 `list`，但到 `directory` 这个工作目录里查找项目级的技能。
    fn list_at(
        &self,
        directory: Option<&std::path::Path>,
    ) -> Result<Vec<SkillSummary>, ExtensionError> {
        let _ = directory;
        self.list()
    }
    /// 同 `get`，但到 `directory` 这个工作目录里查找项目级的技能。
    fn get_at(
        &self,
        name: &str,
        directory: Option<&std::path::Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        let _ = directory;
        self.get(name)
    }
    /// 重新扫描这个来源，返回发现的资产数量和没能加载的候选文件。
    ///
    /// 默认实现调用 [`Self::list_at`]，只统计数量；能识别候选文件的来源
    /// 应当覆盖它，把跳过的文件及原因报告出来。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    fn rescan_at(&self, directory: Option<&std::path::Path>) -> Result<SourceScan, ExtensionError> {
        Ok(SourceScan {
            found: self
                .list_at(directory)?
                .into_iter()
                .map(|skill| skill.name)
                .collect(),
            skipped: Vec::new(),
        })
    }
    /// 删除这个来源提供的、名为 `name` 的资产，返回是否真的删掉了东西。
    ///
    /// 删除必须由来源自己完成：只有它持有资产在磁盘上的原生路径。
    /// `SkillSummary::path` 是给人看的展示字符串，其中的目录分隔符已被
    /// 统一成正斜杠，而在 Unix 上反斜杠可以是文件名的一部分，拿它当路径
    /// 用会指向别处。不提供删除的来源保持默认实现，返回 `Unsupported`。
    fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        let _ = name;
        Err(ExtensionError::Unsupported(
            "this skill source cannot remove assets".to_owned(),
        ))
    }
    /// 同 `remove`，但要删除的技能到 `directory` 这个工作目录里查找。
    fn remove_at(
        &self,
        name: &str,
        directory: Option<&std::path::Path>,
    ) -> Result<bool, ExtensionError> {
        let _ = directory;
        self.remove(name)
    }
    /// 这个来源所在的层；默认是用户级 [`ExtensionScope::User`]。
    fn scope(&self) -> ExtensionScope {
        ExtensionScope::User
    }
    /// 同一 scope 内的次级排序键。默认为 `0`。
    fn priority(&self) -> u32 {
        0
    }
}

/// 提示词命令候选的一个来源。`scope()` 和 `priority()` 的用法见
/// [`SkillProvider`]，带工作目录的方法见那里以 `_at` 结尾的方法。
pub trait CommandProvider: Send + Sync + 'static {
    /// 列出这个来源提供的全部命令。
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError>;
    /// 按名称取出一个命令的完整内容；没有这个命令时返回
    /// [`ExtensionError::NotFound`]。
    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError>;
    /// 同 `list`，但到 `directory` 这个工作目录里查找项目级的命令。
    fn list_at(
        &self,
        directory: Option<&std::path::Path>,
    ) -> Result<Vec<CommandSummary>, ExtensionError> {
        let _ = directory;
        self.list()
    }
    /// 同 `list_at`，但返回每个命令的完整内容，即摘要连同正文。
    ///
    /// 默认实现在 [`Self::list_at`] 的结果上逐条调用 [`Self::get_at`]，每条命令
    /// 读取两次文件；持有文件内容的来源应该改写它，只扫描一遍。
    fn definitions_at(
        &self,
        directory: Option<&std::path::Path>,
    ) -> Result<Vec<CommandDefinition>, ExtensionError> {
        self.list_at(directory)?
            .into_iter()
            .map(|summary| self.get_at(&summary.name, directory))
            .collect()
    }
    /// 同 `get`，但到 `directory` 这个工作目录里查找项目级的命令。
    fn get_at(
        &self,
        name: &str,
        directory: Option<&std::path::Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        let _ = directory;
        self.get(name)
    }
    /// 重新扫描这个来源，返回发现的资产数量和没能加载的候选文件。
    ///
    /// 含义与 [`SkillProvider::rescan_at`] 相同。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    fn rescan_at(&self, directory: Option<&std::path::Path>) -> Result<SourceScan, ExtensionError> {
        Ok(SourceScan {
            found: self
                .list_at(directory)?
                .into_iter()
                .map(|command| command.name)
                .collect(),
            skipped: Vec::new(),
        })
    }
    /// 删除这个来源提供的、名为 `name` 的资产，返回是否真的删掉了东西。
    ///
    /// 与 [`SkillProvider::remove`] 同理：删除必须由持有原生路径的来源完成，
    /// 不能把展示用的 `CommandSummary::path` 当作文件路径。不提供删除的来源
    /// 保持默认实现，返回 `Unsupported`。
    fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        let _ = name;
        Err(ExtensionError::Unsupported(
            "this command source cannot remove assets".to_owned(),
        ))
    }
    /// 同 `remove`，但要删除的命令到 `directory` 这个工作目录里查找。
    fn remove_at(
        &self,
        name: &str,
        directory: Option<&std::path::Path>,
    ) -> Result<bool, ExtensionError> {
        let _ = directory;
        self.remove(name)
    }
    /// 这个来源所在的层；默认是用户级 [`ExtensionScope::User`]。
    fn scope(&self) -> ExtensionScope {
        ExtensionScope::User
    }
    /// 同一 scope 内的次级排序键。默认为 `0`。
    fn priority(&self) -> u32 {
        0
    }
}

/// 技能与命令的操作失败的种类。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExtensionError {
    /// 没有这个名字的技能或命令。
    #[error("extension {0} was not found")]
    NotFound(String),
    /// 技能或命令已被禁用。
    #[error("extension {0} is disabled")]
    Disabled(String),
    /// 调用方不能调用这个资产：`UserOnly` 的技能被模型调用，或者文件头关闭了
    /// 这一方的调用。
    #[error("extension {0} is not available to the {1}")]
    NotInvocable(String, &'static str),
    /// 文件的内容不合法。
    #[error("extension {0} is invalid: {1}")]
    Invalid(String, String),
    /// 资产被锁定（插件来源），不能更改其状态。
    #[error("extension {0} is locked by its provider")]
    Locked(String),
    /// 存放技能或命令的文件暂时无法访问。
    #[error("extension storage is unavailable: {0}")]
    Unavailable(String),
    /// 这个来源不提供该操作（例如由插件或 MCP 提供的资产不能被删除）。
    #[error("operation not supported by this extension source: {0}")]
    Unsupported(String),
}

impl ExtensionError {
    /// 是否表示调用方没有权限使用这个资产。
    pub fn is_not_invocable(&self) -> bool {
        matches!(self, Self::NotInvocable(_, _) | Self::Disabled(_))
    }
}
