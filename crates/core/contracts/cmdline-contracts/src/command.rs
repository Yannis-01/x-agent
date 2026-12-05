use std::{collections::BTreeMap, ffi::OsString, future::Future, pin::Pin, sync::Arc};

use cordis_plugin_sdk::{Context, Service};
use serde_json::Value;
use thiserror::Error;

/// How a command is selected from the command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandRoute {
    /// A flag at the command root. The first spelling is canonical.
    Flag(Vec<String>),
    /// A command path with optional aliases for its parent.
    Subcommand {
        /// Canonical path in order.
        path: Vec<String>,
        /// Alternate first segment for a two-segment path.
        parent_aliases: Vec<String>,
    },
    /// Receives the original arguments when no explicit command claims them.
    Fallback,
}

/// A special role the parser can recognize without knowing the command ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommandRole {
    /// An ordinary command.
    #[default]
    Command,
    /// Provides help in the requested scope.
    Help,
    /// Provides version information.
    Version,
}

/// Declaration of a positional input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PositionalSpec {
    /// Name passed to the command backend.
    pub name: String,
    /// Help text.
    pub description: String,
    /// Whether parsing requires the positional.
    pub required: bool,
}

/// A boolean or single-value long option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionSpec {
    /// Option and lookup name without its leading dashes.
    pub name: String,
    /// Help text.
    pub description: String,
    /// Whether the option consumes a value.
    pub takes_value: bool,
}

/// The shared declaration used for registration, parsing and help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// Internal command identity.
    pub id: String,
    /// Spelling and aliases.
    pub route: CommandRoute,
    /// Command description.
    pub description: String,
    /// Special parsing role.
    pub role: CommandRole,
    /// Ordered positional inputs.
    pub positionals: Vec<PositionalSpec>,
    /// Command-local options.
    pub options: Vec<OptionSpec>,
}

impl CommandSpec {
    /// Declare a root flag and its alternate spellings.
    pub fn flag(id: &str, spellings: &[&str], description: &str) -> Self {
        Self::new(id, CommandRoute::Flag(strings(spellings)), description)
    }

    /// Declare a one- or two-segment subcommand.
    pub fn subcommand(id: &str, path: &[&str], description: &str) -> Self {
        Self::new(
            id,
            CommandRoute::Subcommand {
                path: strings(path),
                parent_aliases: Vec::new(),
            },
            description,
        )
    }

    /// Declare the default command for otherwise unclaimed arguments.
    pub fn fallback(id: &str, description: &str) -> Self {
        Self::new(id, CommandRoute::Fallback, description)
    }

    fn new(id: &str, route: CommandRoute, description: &str) -> Self {
        Self {
            id: id.into(),
            route,
            description: description.into(),
            role: CommandRole::Command,
            positionals: Vec::new(),
            options: Vec::new(),
        }
    }

    /// Add an alias for a two-segment command's parent.
    pub fn with_parent_alias(mut self, alias: &str) -> Self {
        if let CommandRoute::Subcommand { parent_aliases, .. } = &mut self.route {
            parent_aliases.push(alias.into());
        }
        self
    }

    /// Declare a positional argument.
    pub fn with_positional(mut self, name: &str, description: &str, required: bool) -> Self {
        self.positionals.push(PositionalSpec {
            name: name.into(),
            description: description.into(),
            required,
        });
        self
    }

    /// Declare this root option as the help provider.
    pub fn as_help(mut self) -> Self {
        self.role = CommandRole::Help;
        self
    }

    /// Declare this root option as the version provider.
    pub fn as_version(mut self) -> Self {
        self.role = CommandRole::Version;
        self
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// The part of the registered CLI that help should describe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelpScope {
    /// The entire command line.
    Root,
    /// A specific command or command group.
    Command(Vec<String>),
}

/// Dynamic help data for one invocation.
#[derive(Clone, Debug)]
pub struct HelpRequest {
    /// Path scope.
    pub scope: HelpScope,
    /// The declarations used for this parse.
    pub commands: Arc<[CommandSpec]>,
    /// Accepted output formats in display order.
    pub output_formats: &'static [&'static str],
}

/// A parsed invocation before or after normalization.
#[derive(Clone, Debug, Default)]
pub struct CommandIntent {
    /// The target command ID.
    pub id: String,
    /// Named positional values.
    pub positionals: BTreeMap<String, String>,
    /// Named option values.
    pub options: BTreeMap<String, OptionValue>,
    /// Original operating-system arguments.
    pub raw_args: Arc<[OsString]>,
    /// The request when dispatching help.
    pub help: Option<HelpRequest>,
}

/// Canonical value of a parsed option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OptionValue {
    /// A present boolean flag.
    Present,
    /// One value.
    Text(String),
}

/// A command result with structured data and text presentation.
#[derive(Debug)]
pub struct CommandResult {
    /// Native JSON data for automated callers.
    pub data: Value,
    /// Text presentation for terminal users.
    pub display: String,
}

impl CommandResult {
    /// Pair a structured result with its display text.
    pub fn new(data: Value, display: impl Into<String>) -> Self {
        Self {
            data,
            display: display.into(),
        }
    }
}

/// An invalid command line or normalized intent.
#[derive(Debug, Error)]
#[error("{0}")]
pub struct ArgumentError(pub String);

/// A failure during command execution.
#[derive(Debug, Error)]
#[error("{0}")]
pub struct CommandError(pub String);

/// Asynchronous result returned by a command group.
pub type CommandFuture<'a> =
    Pin<Box<dyn Future<Output = Result<CommandResult, CommandError>> + Send + 'a>>;

/// Backend supplied by a command group's Cordis plugin.
pub trait CommandGroupBackend: Send + Sync + 'static {
    /// Validate the normalized intent before the pre-execution event.
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError>;

    /// Execute the command through the registered endpoint.
    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a>;
}

/// Service published in a fresh Realm each time a command group starts.
pub struct CommandGroupService(Arc<dyn CommandGroupBackend>);

impl CommandGroupService {
    /// Build a service for a command implementation.
    pub fn new(backend: impl CommandGroupBackend) -> Self {
        Self(Arc::new(backend))
    }

    pub(crate) fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        self.0.validate(intent)
    }

    pub(crate) async fn execute(
        &self,
        caller: &Context,
        intent: &CommandIntent,
    ) -> Result<CommandResult, CommandError> {
        self.0.execute(caller, intent).await
    }
}

impl Service for CommandGroupService {
    const NAME: &'static str = "cmdline.command-group";
}
