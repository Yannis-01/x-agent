//! `/`-invocation for each skill, kept in sync with the catalogue.
//!
//! Every discovered skill is registered as `/<skillname>` in the shared slash
//! registry. Invoking it submits the skill body as a user turn. A poll-based
//! synchroniser registers new skills and unregisters removed ones so the
//! command surface follows the files without a restart.

use skill_command_contracts::{
    SkillCatalogService, SlashCommandRegistration, SlashCommandRegistryService,
};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

struct SkillInvocation {
    catalog: Arc<SkillCatalogService>,
    name: Arc<str>,
}

impl SlashCommandHandler for SkillInvocation {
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

/// Tracks which skill names currently have a registered command so the
/// synchroniser only touches the difference on each poll.
#[derive(Default)]
pub struct SkillSlashSync {
    registered: Mutex<Vec<SlashCommandRegistration>>,
}

impl SkillSlashSync {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reconcile the registry with the current catalogue. Idempotent.
    pub fn sync(&self, registry: &SlashCommandRegistryService, catalog: &Arc<SkillCatalogService>) {
        let mut names: Vec<String> = match catalog.list() {
            Ok(skills) => skills.into_iter().map(|skill| skill.name).collect(),
            Err(error) => {
                tracing::warn!(error = %error, "skill slash sync skipped");
                return;
            }
        };
        names.sort();
        let Ok(mut registered) = self.registered.lock() else {
            return;
        };
        // Unregister commands whose skill disappeared.
        registered.retain(|registration| names.iter().any(|name| name == registration.name()));
        // Register commands for newly discovered skills.
        for name in &names {
            let exists = registered
                .iter()
                .any(|registration| registration.name() == name);
            if exists {
                continue;
            }
            let description = catalog
                .get(name)
                .map(|skill| skill.summary.description)
                .unwrap_or_default();
            match registry.register(
                name,
                &description,
                &[],
                Arc::new(SkillInvocation {
                    catalog: catalog.clone(),
                    name: Arc::from(name.as_str()),
                }),
            ) {
                Ok(registration) => registered.push(registration),
                Err(error) => {
                    tracing::warn!(command = %name, error = %error, "skill slash registration skipped")
                }
            }
        }
    }
}
