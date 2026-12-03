//! `/`-invocation for each command asset, kept in sync with the catalogue.
//!
//! Every discovered `.md` command is registered as `/<name>` (subdirectories
//! form a `:` namespace, so `team/fix.md` → `/team:fix`). Invoking it submits
//! the prompt body as a user turn. A poll-based synchroniser registers new
//! commands and unregisters removed ones so the surface follows the files.

use skill_command_contracts::{
    CommandCatalogService, SlashCommandRegistration, SlashCommandRegistryService,
};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

struct CommandInvocation {
    catalog: Arc<CommandCatalogService>,
    name: Arc<str>,
}

impl SlashCommandHandler for CommandInvocation {
    fn execute<'a>(
        &'a self,
        _raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            let body = self.catalog.load(&self.name).map_err(|error| {
                SlashCommandError::Failed(self.name.to_string(), error.to_string())
            })?;
            Ok(SlashCommandResult::Submit(body))
        })
    }
}

/// Tracks which command names currently have a registered `/`-command so the
/// synchroniser only touches the difference on each poll.
#[derive(Default)]
pub struct CommandSlashSync {
    registered: Mutex<Vec<SlashCommandRegistration>>,
}

impl CommandSlashSync {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reconcile the registry with the current catalogue. Idempotent.
    pub fn sync(
        &self,
        registry: &SlashCommandRegistryService,
        catalog: &Arc<CommandCatalogService>,
    ) {
        let mut names: Vec<String> = match catalog.list() {
            Ok(commands) => commands.into_iter().map(|command| command.name).collect(),
            Err(error) => {
                tracing::warn!(error = %error, "command slash sync skipped");
                return;
            }
        };
        names.sort();
        let Ok(mut registered) = self.registered.lock() else {
            return;
        };
        registered.retain(|registration| names.iter().any(|name| name == registration.name()));
        for name in &names {
            if registered
                .iter()
                .any(|registration| registration.name() == name)
            {
                continue;
            }
            let description = catalog
                .get(name)
                .map(|command| command.summary.description)
                .unwrap_or_default();
            match registry.register(
                name,
                &description,
                &[],
                Arc::new(CommandInvocation {
                    catalog: catalog.clone(),
                    name: Arc::from(name.as_str()),
                }),
            ) {
                Ok(registration) => registered.push(registration),
                Err(error) => {
                    tracing::warn!(command = %name, error = %error, "command slash registration skipped")
                }
            }
        }
    }
}
