//! File-backed agent extensions (skills and prompt commands).
//!
//! This first delivery exposes a name, a description and the Markdown body.
//! Invocation policy, parameters and richer frontmatter are deliberately
//! deferred; these values contain no filesystem or Cordis types so every layer
//! can depend on them.

/// Where an asset comes from. Only two scopes exist in this delivery:
/// `Project` overrides `User` when both provide the same name.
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
    /// Optional routing guidance from `when_to_use` / `when-to-use`.
    pub when_to_use: Option<String>,
    /// Optional version from frontmatter; file-backed skills usually omit it.
    pub version: Option<String>,
    pub scope: ExtensionScope,
    pub enabled: bool,
    pub path: String,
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

/// One source of skill candidates. Providers only own discovery and loading;
/// the registry owns merge, visibility and lookup.
///
/// `scope()` and `priority()` decide how names collide across providers:
/// the higher scope wins first (`Project` > `User`), then the higher
/// priority, then registration order. Both have defaults so a provider that
/// does not care keeps working unchanged.
pub trait SkillProvider: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError>;
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError>;
    fn scope(&self) -> ExtensionScope {
        ExtensionScope::User
    }
    /// Tie-breaker within the same scope. Defaults to `0`.
    fn priority(&self) -> u32 {
        0
    }
}

/// One source of prompt-command candidates. See [`SkillProvider`] for how
/// `scope()` and `priority()` are used.
pub trait CommandProvider: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError>;
    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError>;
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
    /// The asset is locked (plugin/MCP source); its state cannot be changed.
    #[error("extension {0} is locked by its provider")]
    Locked(String),
    #[error("extension storage is unavailable: {0}")]
    Unavailable(String),
}
