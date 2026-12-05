//! 文件型 Agent 扩展（技能与提示词命令）。
//!
//! 本次交付只暴露名称、描述和 Markdown 正文。调用策略、参数和更丰富的
//! frontmatter 刻意留到后续；这些值不包含文件系统或 Cordis 类型，因此每一层
//! 都可以依赖它们。

/// 资产的来源。本次交付只有两个 scope：同名时 `Project` 覆盖 `User`。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ExtensionScope {
    User,
    Project,
}

impl ExtensionScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

impl std::fmt::Display for ExtensionScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    /// 来自 `when_to_use` / `when-to-use` 的可选路由提示。
    pub when_to_use: Option<String>,
    /// 来自 frontmatter 的可选版本号；文件型技能通常不填。
    pub version: Option<String>,
    pub scope: ExtensionScope,
    pub enabled: bool,
    pub path: String,
    /// 技能是否为目录形式（`<name>/SKILL.md`）。删除时据此决定移除整个
    /// 目录还是只移除 `path` 这一个文件。不能从文件名推断：根目录下直接
    /// 放置的 `SKILL.md` 是单文件技能，按文件名推断会把它的父目录——也就是
    /// 整个技能根目录——删掉。仅内部使用，不进入对外的响应。
    pub is_bundle: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillDefinition {
    pub summary: SkillSummary,
    pub content: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandSummary {
    pub name: String,
    pub description: String,
    pub scope: ExtensionScope,
    pub path: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandDefinition {
    pub summary: CommandSummary,
    pub content: String,
}

/// 技能候选的一个来源。Provider 只负责发现和加载；合并、可见性和查找由
/// 注册表负责。
///
/// `scope()` 和 `priority()` 决定多个 Provider 之间的同名裁决：先比 scope
/// （`Project` > `User`），再比 priority，最后按注册顺序。两者都有默认实现，
/// 不关心这些的 Provider 无需改动即可继续工作。
pub trait SkillProvider: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError>;
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError>;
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
    /// 在这个来源里新建一个名为 `name` 的空技能，返回是否新建了。
    ///
    /// 同名技能已经存在而 `overwrite` 为 `false` 时什么都不写，返回 `false`；
    /// `overwrite` 为 `true` 时替换原有的那一份。新建的技能带最小的
    /// frontmatter，正文留待调用方或用户补充。不提供新建的来源保持默认实现，
    /// 返回 `Unsupported`。
    fn add(&self, name: &str, overwrite: bool) -> Result<bool, ExtensionError> {
        let _ = (name, overwrite);
        Err(ExtensionError::Unsupported(
            "this skill source cannot add assets".to_owned(),
        ))
    }
    fn scope(&self) -> ExtensionScope {
        ExtensionScope::User
    }
    /// 同一 scope 内的次级排序键。默认为 `0`。
    fn priority(&self) -> u32 {
        0
    }
}

/// 提示词命令候选的一个来源。`scope()` 和 `priority()` 的用法见
/// [`SkillProvider`]。
pub trait CommandProvider: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError>;
    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError>;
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
    fn scope(&self) -> ExtensionScope {
        ExtensionScope::User
    }
    fn priority(&self) -> u32 {
        0
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExtensionError {
    #[error("extension {0} was not found")]
    NotFound(String),
    #[error("extension {0} is disabled")]
    Disabled(String),
    #[error("extension {0} is invalid: {1}")]
    Invalid(String, String),
    /// 资产被锁定（插件/MCP 来源），不能更改其状态。
    #[error("extension {0} is locked by its provider")]
    Locked(String),
    #[error("extension storage is unavailable: {0}")]
    Unavailable(String),
    /// 这个来源不提供该操作（例如由插件或 MCP 提供的资产不能被删除）。
    #[error("operation not supported by this extension source: {0}")]
    Unsupported(String),
}
