//! Cordis service slot for the slash-command registry.
//!
//! Feature plugins register commands here; TUI/HTTP adapters dispatch through
//! the same service. The registry itself owns no command implementations.

use crate::slash_command::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
    valid_command_name,
};
use cordis_rs::Service;
use std::{future::Future, pin::Pin, sync::Arc};

/// Public description of one registered command, used for help and completion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SlashCommandDescriptor {
    pub name: String,
    pub description: String,
    pub aliases: Vec<String>,
}

pub trait SlashCommandRegistryBackend: Send + Sync + 'static {
    /// Register under `name`; aliases resolve to the same handler. Returns
    /// the generation token used for stale-safe removal.
    fn register(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<u64, SlashCommandError>;
    /// Remove the exact registration. The generation token prevents a stale
    /// handle from removing a newer command registered under the same name.
    fn unregister(&self, name: &str, aliases: &[String], generation: u64);
    fn list(&self) -> Vec<SlashCommandDescriptor>;
    fn dispatch<'a>(
        &'a self,
        name: &'a str,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>;
}

/// Dropping the handle unregisters the exact command and its aliases. Keeping
/// it in the owning plugin's generation cleanup ties the command's lifetime to
/// the plugin that contributed it.
pub struct SlashCommandRegistration {
    backend: Arc<dyn SlashCommandRegistryBackend>,
    name: String,
    aliases: Vec<String>,
    generation: u64,
}

impl SlashCommandRegistration {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Generation token of this registration, for stale-safe diagnostics.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Test-only: build a stale handle to prove old generations cannot remove
    /// newer registrations. Not part of the public plugin-author surface.
    #[doc(hidden)]
    pub fn stale(backend: &SlashCommandRegistryService, name: &str, generation: u64) -> Self {
        Self {
            backend: backend.0.clone(),
            name: name.to_owned(),
            aliases: Vec::new(),
            generation,
        }
    }
}

impl Drop for SlashCommandRegistration {
    fn drop(&mut self) {
        self.backend
            .unregister(&self.name, &self.aliases, self.generation);
    }
}

#[derive(Clone)]
pub struct SlashCommandRegistryService(Arc<dyn SlashCommandRegistryBackend>);

impl SlashCommandRegistryService {
    pub fn new(backend: impl SlashCommandRegistryBackend) -> Self {
        Self(Arc::new(backend))
    }

    pub fn register(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<SlashCommandRegistration, SlashCommandError> {
        if !valid_command_name(name) {
            return Err(SlashCommandError::InvalidName(name.to_owned()));
        }
        for alias in aliases {
            if !valid_command_name(alias) {
                return Err(SlashCommandError::InvalidName(alias.to_string()));
            }
        }
        let generation = self.0.register(name, description, aliases, handler)?;
        Ok(SlashCommandRegistration {
            backend: self.0.clone(),
            name: name.to_owned(),
            aliases: aliases.iter().map(|alias| alias.to_string()).collect(),
            generation,
        })
    }

    pub fn list(&self) -> Vec<SlashCommandDescriptor> {
        self.0.list()
    }

    pub async fn dispatch<'a>(
        &'a self,
        name: &'a str,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Result<SlashCommandResult, SlashCommandError> {
        self.0.dispatch(name, raw_args, context).await
    }

    /// Dispatch a raw `/name args` line. Non-slash input is rejected.
    pub async fn dispatch_line<'a>(
        &'a self,
        line: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Result<SlashCommandResult, SlashCommandError> {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('/') else {
            return Err(SlashCommandError::InvalidArgument(
                trimmed.to_owned(),
                "expected a /command".to_owned(),
            ));
        };
        let (name, raw_args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let name = name.trim();
        if name.is_empty() {
            return Err(SlashCommandError::InvalidArgument(
                trimmed.to_owned(),
                "missing command name".to_owned(),
            ));
        }
        self.dispatch(name, raw_args.trim_start(), context).await
    }
}

impl Service for SlashCommandRegistryService {
    const NAME: &'static str = "codeagent.slash-command.registry";
}
