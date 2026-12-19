//! 子代理定义的领域类型和来源端口。不含 Cordis 或文件系统类型。

use std::collections::BTreeMap;

/// 定义的来源。声明顺序就是同名裁决时的优先级：排在前面的来源胜出。
///
/// 内置定义优先于任何文件，项目级目录优先于用户级目录，因此用户无法用同名
/// 文件覆盖内置子代理，项目里的定义则可以覆盖个人目录里的同名定义。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum AgentSource {
    /// 进程内的内置定义，只读。
    Builtin,
    /// 由插件包提供的定义。本次交付没有插件来源，这个取值留给来源注册口。
    Plugin,
    /// 项目级目录 `<项目>/.cac/agents/`。
    Project,
    /// `CODEAGENT3_ADDITIONAL_ASSETS_DIR/agents` 只读来源。
    Additional,
    /// 用户级目录 `~/.cac/agents/`。
    User,
    /// 项目本地目录 `<工作目录>/.cac/local/agents/`。
    Local,
    /// Project-level OpenCode compatibility directories and inline configuration.
    OpenCodeProject,
    /// User-level OpenCode compatibility directories and inline configuration.
    OpenCodeUser,
    /// Project-level Claude compatibility directories.
    ClaudeProject,
    /// User-level Claude compatibility directories.
    ClaudeUser,
    /// Project-level generic `.agents` compatibility directories.
    AgentsProject,
    /// User-level generic `.agents` compatibility directories.
    AgentsUser,
}

impl AgentSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Plugin => "plugin",
            Self::Project => "project",
            Self::Additional => "additional",
            Self::User => "user",
            Self::Local => "local",
            Self::OpenCodeProject | Self::OpenCodeUser => "opencode",
            Self::ClaudeProject | Self::ClaudeUser => "claude",
            Self::AgentsProject | Self::AgentsUser => "agents",
        }
    }
}

impl std::fmt::Display for AgentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 一份定义可以作为子代理、作为主代理，还是两者都可以。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AgentMode {
    #[default]
    Subagent,
    Primary,
    All,
}

impl AgentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Subagent => "subagent",
            Self::Primary => "primary",
            Self::All => "all",
        }
    }
}

/// 推理强度：几个命名级别之一，或者一个正整数。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentEffort {
    Low,
    Medium,
    High,
    Max,
    Xhigh,
    Level(u32),
}

impl std::fmt::Display for AgentEffort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Low => f.write_str("low"),
            Self::Medium => f.write_str("medium"),
            Self::High => f.write_str("high"),
            Self::Max => f.write_str("max"),
            Self::Xhigh => f.write_str("xhigh"),
            Self::Level(level) => write!(f, "{level}"),
        }
    }
}

/// 子代理记忆的持久化作用域。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentMemory {
    User,
    Project,
    Local,
}

impl AgentMemory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }
}

/// 子代理的权限模式。未声明时继承父级，所以没有默认取值。
///
/// `bubble` 只在 `agent.md` 定义里可以声明：它不是第七种会话权限模式，而是这条定义的派发语义
/// ——子代理沿用调用方会话当前的权限模式运行，它提出的询问照常冒泡到父会话等待答复，不按
/// "无人值守"改写为拒绝。会话权限模式、创建会话参数与派发覆盖仍然只认六种模式。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentPermissionMode {
    Default,
    Plan,
    AcceptEdits,
    DontAsk,
    BypassPermissions,
    Auto,
    /// 继承调用方会话的权限模式，询问冒泡到父会话；只在定义里可声明。
    Bubble,
}

impl AgentPermissionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Plan => "plan",
            Self::AcceptEdits => "acceptEdits",
            Self::DontAsk => "dontAsk",
            Self::BypassPermissions => "bypassPermissions",
            Self::Auto => "auto",
            Self::Bubble => "bubble",
        }
    }
}

/// 隔离方式。目前只有临时 git worktree 一种。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentIsolation {
    Worktree,
}

impl AgentIsolation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
        }
    }
}

/// `mcpServers` 的一项。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentMcpServer {
    /// 按名称引用一个已配置的服务器。
    Named(String),
    /// 内联定义一个只供这个子代理使用的服务器。
    Inline(BTreeMap<String, serde_json::Value>),
}

/// frontmatter 中名称和描述之外的全部字段。
///
/// 这些字段决定子代理运行时的行为，但它们的含义由执行子代理的一方解释。
/// 这里只保证取值已经过基本的格式校验；定义里写了无效取值的字段按未声明处理。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentConfig {
    pub mode: AgentMode,
    /// 可用工具的白名单。`None` 表示未声明，即继承全部工具。
    pub tools: Option<Vec<String>>,
    /// 从继承或声明的工具中排除的工具。
    pub disallowed_tools: Vec<String>,
    /// 模型标识；`inherit` 表示继承父级。
    pub model: Option<String>,
    pub effort: Option<AgentEffort>,
    /// 停止前的最大轮数；`None` 表示不限制。
    pub max_turns: Option<u32>,
    pub memory: Option<AgentMemory>,
    pub permission_mode: Option<AgentPermissionMode>,
    /// 启动时预加载的技能名称。
    pub skills: Vec<String>,
    pub mcp_servers: Vec<AgentMcpServer>,
    /// 生命周期 hooks，键是事件名，值保持定义里的原样。
    pub hooks: BTreeMap<String, serde_json::Value>,
    /// 是否始终作为后台任务运行。
    pub background: bool,
    pub isolation: Option<AgentIsolation>,
    pub color: Option<String>,
    /// Whether this definition may be selected directly by a user-facing picker.
    pub user_invocable: bool,
    /// 作为主会话代理运行时的初始提示。
    pub initial_prompt: Option<String>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            mode: AgentMode::default(),
            tools: None,
            disallowed_tools: Vec::new(),
            model: None,
            effort: None,
            max_turns: None,
            memory: None,
            permission_mode: None,
            skills: Vec::new(),
            mcp_servers: Vec::new(),
            hooks: BTreeMap::new(),
            background: false,
            isolation: None,
            color: None,
            user_invocable: true,
            initial_prompt: None,
        }
    }
}

/// 一个子代理的定义。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentDefinition {
    /// 唯一标识。
    pub name: String,
    /// 用途说明。模型据此判断何时把任务委托给这个子代理，它也是列表里的展示文本。
    pub description: String,
    pub source: AgentSource,
    /// 定义文件的位置，仅供展示：目录分隔符已统一成正斜杠，不能当作文件路径
    /// 使用。内置定义没有文件，这里是空字符串。
    pub path: String,
    /// 系统提示：定义文件里 frontmatter 之后的正文。
    pub system_prompt: String,
    pub config: AgentConfig,
}

/// 新建或修改一份定义时可以写入的字段。
///
/// `None` 表示不写入这个字段：新建的定义不声明它，修改时保留文件里原有的值。
/// 清空一个可选字段（例如去掉 `model`）用空字符串或空的工具列表表达。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AgentFields {
    /// 用途说明；新建时必须给出。
    pub description: Option<String>,
    /// 系统提示；新建时必须给出。
    pub system_prompt: Option<String>,
    /// 工具白名单。空列表和只含 `"*"` 的列表都表示不限制工具，写入时省略该字段。
    pub tools: Option<Vec<String>>,
    /// 模型标识，可以是 `inherit`。
    pub model: Option<String>,
    pub color: Option<String>,
}

/// 查询或加载定义时可能出现的错误。错误信息不包含文件内容。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AgentCatalogError {
    #[error("subagent {0} was not found")]
    NotFound(String),
    #[error("subagent {0} is invalid: {1}")]
    Invalid(String, String),
    #[error("subagent {0} already exists")]
    Conflict(String),
    /// 这个来源不提供该操作，例如内置定义只读，或者请求的作用域没有对应的目录。
    #[error("operation not supported by this subagent source: {0}")]
    Unsupported(String),
    #[error("subagent catalogue is unavailable: {0}")]
    Unavailable(String),
}

/// 一次重新扫描的结果：这个来源发现了哪些定义，以及有哪些定义文件没能加载。
///
/// 供 `server.reload` 一类的显式重载汇报结果使用。文件型来源每次查询都
/// 重新扫描，重载对它们的意义就是立即再扫一遍并把结果报告出来。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AgentScan {
    /// 发现的定义的名称，按发现的顺序排列。目录汇总多个来源时按名称去重。
    pub found: Vec<String>,
    /// 没能加载的定义文件：文件名（不含路径）和原因。
    pub skipped: Vec<(String, String)>,
}

/// 子代理定义的一个来源。Provider 只负责发现自己能提供的定义；同名裁决由
/// 目录负责。
pub trait AgentProvider: Send + Sync + 'static {
    /// 这个来源提供的全部定义。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError>;
    /// 未提供该名称时返回 `NotFound`。
    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError>;
    /// Directory-aware listing. Providers whose contents do not depend on the
    /// request directory inherit the ordinary listing behavior.
    fn list_at(
        &self,
        _directory: Option<&std::path::Path>,
    ) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        self.list()
    }
    /// Directory-aware lookup, analogous to [`Self::list_at`].
    fn get_at(
        &self,
        name: &str,
        _directory: Option<&std::path::Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.get(name)
    }
    /// 这个来源在同名裁决中的层级。
    fn source(&self) -> AgentSource;
    /// 同一来源内的次级排序键，数值大的优先。默认为 `0`。
    fn priority(&self) -> u32 {
        0
    }

    /// 重新扫描这个来源，返回发现的定义名称和没能加载的定义文件。
    ///
    /// 默认实现调用 [`Self::list`]，只收集名称；能识别定义文件的来源应当
    /// 覆盖它，把跳过的文件及原因报告出来。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    fn rescan(&self) -> Result<AgentScan, AgentCatalogError> {
        Ok(AgentScan {
            found: self
                .list()?
                .into_iter()
                .map(|definition| definition.name)
                .collect(),
            skipped: Vec::new(),
        })
    }

    /// 在这个来源里新建一份名为 `name` 的定义，返回写入后的定义。
    ///
    /// 来源里已经有同名定义，或者已经有一个同名文件时返回 `Conflict`，不覆盖
    /// 已有的内容。不提供写入的来源保持默认实现，返回 `Unsupported`。
    fn create(
        &self,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let _ = (name, fields);
        Err(AgentCatalogError::Unsupported(
            "this subagent source cannot create definitions".to_owned(),
        ))
    }

    /// 修改这个来源里名为 `name` 的定义，返回修改后的定义。
    ///
    /// 只改写 `fields` 里给出的字段，文件里其余内容保持原样。没有这个名称时
    /// 返回 `NotFound`。
    fn update(
        &self,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let _ = (name, fields);
        Err(AgentCatalogError::Unsupported(
            "this subagent source cannot update definitions".to_owned(),
        ))
    }

    /// 删除这个来源里名为 `name` 的定义文件，返回被删除的定义；这个来源里
    /// 没有它时返回 `Ok(None)`。
    ///
    /// 删除必须由来源自己完成：只有它持有文件在磁盘上的原生路径。
    fn remove(&self, name: &str) -> Result<Option<AgentDefinition>, AgentCatalogError> {
        let _ = name;
        Err(AgentCatalogError::Unsupported(
            "this subagent source cannot remove definitions".to_owned(),
        ))
    }
}
