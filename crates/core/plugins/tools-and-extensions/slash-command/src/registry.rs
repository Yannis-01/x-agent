//! In-memory registry: name/alias lookup, registration ownership and dispatch.

use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
};
use skill_command_contracts::{SlashCommandDescriptor, SlashCommandRegistryBackend};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

type DispatchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>;

struct Entry {
    description: String,
    aliases: Vec<String>,
    handler: Arc<dyn SlashCommandHandler>,
}

#[derive(Default)]
struct State {
    /// Primary name -> entry.
    entries: BTreeMap<String, Entry>,
    /// Alias -> primary name.
    aliases: HashMap<String, String>,
    /// Owned names (primary + aliases) -> generation, for stale-safe removal.
    owners: HashMap<String, u64>,
    next_generation: u64,
}

impl State {
    fn is_taken(&self, key: &str) -> bool {
        self.entries.contains_key(key) || self.aliases.contains_key(key)
    }

    /// Remove only when every owned key still belongs to `generation`. A
    /// re-registered name is left untouched.
    fn remove(&mut self, name: &str, aliases: &[String], generation: u64) {
        let keys = std::iter::once(name).chain(aliases.iter().map(String::as_str));
        for key in keys {
            if self.owners.get(key) == Some(&generation) {
                self.owners.remove(key);
                self.aliases.remove(key);
                self.entries.remove(key);
            }
        }
    }
}

pub struct SlashCommandRegistry {
    state: Mutex<State>,
}

impl Default for SlashCommandRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SlashCommandRegistry {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>, SlashCommandError> {
        self.state.lock().map_err(|_| {
            SlashCommandError::Failed("<registry>".into(), "registry lock is poisoned".into())
        })
    }
}

impl SlashCommandRegistryBackend for SlashCommandRegistry {
    fn register(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<u64, SlashCommandError> {
        let mut state = self.lock()?;
        if state.is_taken(name) {
            return Err(SlashCommandError::Conflict(name.to_owned()));
        }
        for alias in aliases {
            if state.is_taken(alias) {
                return Err(SlashCommandError::Conflict((*alias).to_owned()));
            }
        }
        let generation = state.next_generation;
        state.next_generation += 1;

        let aliases: Vec<String> = aliases.iter().map(|alias| alias.to_string()).collect();
        for alias in &aliases {
            state.aliases.insert(alias.clone(), name.to_owned());
            state.owners.insert(alias.clone(), generation);
        }
        state.owners.insert(name.to_owned(), generation);
        state.entries.insert(
            name.to_owned(),
            Entry {
                description: description.to_owned(),
                aliases,
                handler,
            },
        );
        Ok(generation)
    }

    fn unregister(&self, name: &str, aliases: &[String], generation: u64) {
        if let Ok(mut state) = self.lock() {
            state.remove(name, aliases, generation);
        }
    }

    fn list(&self) -> Vec<SlashCommandDescriptor> {
        match self.lock() {
            Ok(state) => state
                .entries
                .iter()
                .map(|(name, entry)| SlashCommandDescriptor {
                    name: name.clone(),
                    description: entry.description.clone(),
                    aliases: entry.aliases.clone(),
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn dispatch<'a>(
        &'a self,
        name: &'a str,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> DispatchFuture<'a> {
        // Resolve the handler under the lock, then release it before user code
        // runs so handlers can register or dispatch other commands freely.
        let resolved = self.lock().and_then(|state| {
            let primary: &str = match state.aliases.get(name) {
                Some(primary) => primary.as_str(),
                None => name,
            };
            state
                .entries
                .get(primary)
                .map(|entry| entry.handler.clone())
                .ok_or_else(|| SlashCommandError::Unknown(name.to_owned()))
        });
        Box::pin(async move {
            let handler = resolved?;
            handler.execute(raw_args, context).await
        })
    }
}
