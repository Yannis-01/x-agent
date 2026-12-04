//! What the `permission` commands ask the host to do, and the service slot that carries it.
use cordis_plugin_sdk::Service;
use std::{future::Future, io, pin::Pin, sync::Arc};

/// What a rule does when it matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Behavior {
    /// Run without asking.
    Allow,
    /// Refuse to run.
    Deny,
    /// Ask the user before running.
    Ask,
}

impl Behavior {
    /// The spelling used on the command line and in JSON output.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            "ask" => Some(Self::Ask),
            _ => None,
        }
    }
}

/// A configuration file the user may edit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleOrigin {
    /// The user's global configuration.
    User,
    /// The project's shared configuration.
    Project,
    /// The project's local configuration, which is not shared.
    #[default]
    Local,
}

impl RuleOrigin {
    /// The spelling used on the command line.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "project" => Some(Self::Project),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}

/// One rule: a tool name with optional content, such as `Bash(git status)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleRef {
    /// What the rule does when it matches.
    pub behavior: Behavior,
    /// Tool name, for example `Bash`.
    pub tool: String,
    /// Rule content, for example `git status`.
    pub content: Option<String>,
}

impl RuleRef {
    /// The rule as it is written in a configuration file.
    pub fn raw(&self) -> String {
        match self.content.as_deref() {
            Some(content) if !content.trim().is_empty() => format!("{}({})", self.tool, content),
            _ => self.tool.clone(),
        }
    }
}

/// A rule read from a configuration file.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleItem {
    /// Configuration file the rule comes from.
    pub source: String,
    /// What the rule does when it matches.
    pub behavior: Behavior,
    /// Rule as it is written in the configuration file.
    pub raw_rule: String,
    /// Whether the user may change or remove the rule.
    pub editable: bool,
}

/// A permission mode the product currently offers.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ModeInfo {
    /// Mode identifier, for example `default`.
    pub mode: String,
    /// Display name.
    pub label: String,
}

/// One `permission` command, after its arguments were checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionRequest {
    /// List the available permission modes.
    Modes {
        /// Session whose state should be reflected.
        session_id: Option<String>,
        /// Workspace directory whose configuration should be reflected.
        directory: Option<String>,
    },
    /// List the rules in the configuration files.
    Rules {
        /// Workspace directory to read.
        directory: Option<String>,
        /// Only list rules with this behavior.
        behavior: Option<Behavior>,
    },
    /// Append a rule to an editable configuration file.
    AddRule {
        /// Configuration file to write.
        origin: RuleOrigin,
        /// The rule.
        rule: RuleRef,
        /// Workspace directory to write.
        directory: Option<String>,
    },
    /// Remove a rule from an editable configuration file.
    DeleteRule {
        /// Configuration file to write.
        origin: RuleOrigin,
        /// The rule, matched by its written form.
        rule: RuleRef,
        /// Workspace directory to write.
        directory: Option<String>,
    },
}

/// The outcome of one `permission` command.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PermissionReply {
    /// The available modes.
    Modes {
        /// Mode identifiers with display names.
        modes: Vec<ModeInfo>,
    },
    /// The rules found in the configuration files.
    Rules {
        /// Rules in configuration order.
        rules: Vec<RuleItem>,
    },
    /// A rule was appended.
    Added {
        /// The stored rule.
        rule: RuleItem,
    },
    /// A rule was removed.
    Deleted {
        /// The written form of the removed rule.
        raw_rule: String,
    },
}

/// The host's run of one request; it resolves with the reply or an error.
pub type PermissionRun = Pin<Box<dyn Future<Output = Result<PermissionReply, io::Error>> + Send>>;

/// Reads and changes permission data on behalf of the `permission` commands.
pub trait PermissionBackend: Send + Sync + 'static {
    /// Run one checked request.
    fn execute(&self, request: PermissionRequest) -> PermissionRun;
}

/// Service slot the host fills so the `permission` commands can reach permission data.
#[derive(Clone)]
pub struct PermissionService(Arc<dyn PermissionBackend>);

impl PermissionService {
    /// Publish the host's backend.
    pub fn new(backend: impl PermissionBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn PermissionBackend>) -> Self {
        Self(backend)
    }
    /// Run one checked request.
    pub fn execute(&self, request: PermissionRequest) -> PermissionRun {
        let backend = self.0.clone();
        Box::pin(async move { backend.execute(request).await })
    }
}

impl Service for PermissionService {
    const NAME: &'static str = "codeagent.cli.permission";
}
