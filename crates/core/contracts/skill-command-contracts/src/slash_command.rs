//! Slash-command abstraction: a registry other plugins contribute commands to.
//!
//! The registry never hardcodes commands. Feature plugins (skills, commands,
//! MCP, ...) look the service up and register their own handlers during their
//! `apply` phase. A slash command runs against the host directly and does not
//! create a model message unless its handler explicitly forwards one.

use std::{future::Future, pin::Pin};

/// A command name is lowercase letters, digits, `-`, `_` or `:` without the
/// leading slash (`skills`, `review-rule`, `team:fix`). `:` is the namespace
/// separator used by file-backed command assets. Aliases share the grammar.
pub fn valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '-'
                || character == '_'
                || character == ':'
        })
}

/// One invocable slash command. The handler receives the raw text after the
/// command name and returns a result for the caller to present.
///
/// The boxed future keeps the trait dyn-compatible so the registry can hold
/// `Arc<dyn SlashCommandHandler>` contributed by many plugins.
pub trait SlashCommandHandler: Send + Sync + 'static {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>;
}

/// Identity and cancellation for one invocation. Handlers must not retain the
/// context beyond the call.
pub struct SlashCommandContext<'a> {
    pub session_id: Option<&'a str>,
    pub cancellation: core_contracts::CancellationToken,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SlashCommandResult {
    /// Text shown directly to the user; never sent to the model.
    Text(String),
    /// Content submitted to the model as a user turn, as if the user typed it.
    /// Used by file-backed prompt assets so `/team:fix 42` behaves like pasting
    /// the rendered prompt.
    Submit(String),
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SlashCommandError {
    #[error("command /{0} is not registered")]
    Unknown(String),
    #[error("command name {0:?} is invalid")]
    InvalidName(String),
    #[error("command /{0} is already registered")]
    Conflict(String),
    #[error("command /{0} produced an invalid argument: {1}")]
    InvalidArgument(String, String),
    #[error("command /{0} failed: {1}")]
    Failed(String, String),
}
