use std::{
    collections::BTreeMap,
    convert::Infallible,
    sync::{Arc, Mutex},
};

use cordis_plugin_sdk::{
    Context, GenerationCancellation, ResourceGroup, Service, ServiceRealm, Traceable,
    get_traceable, sdk::ResourceGroupExt,
};
use thiserror::Error;

use crate::{
    ArgumentError, CommandError, CommandGroupService, CommandIntent, CommandResult, CommandRole,
    CommandRoute, CommandSpec,
};

/// Rejection of a command group's declarations or resource registration.
#[derive(Debug, Error)]
pub enum RegistryError {
    /// A declaration cannot be represented by the CLI grammar.
    #[error("invalid declaration for {0}")]
    Invalid(String),
    /// A name, route or special role already exists.
    #[error("conflicting CLI commands: {0} and {1}")]
    Conflict(String, String),
    /// Cordis could not register the group's effect.
    #[error("cannot register command group: {0}")]
    Scope(String),
}

/// Registry service published once per CLI plugin generation.
#[derive(Default)]
pub struct CommandRegistry {
    entries: Arc<Mutex<BTreeMap<String, RegisteredCommand>>>,
}

impl Service for CommandRegistry {
    const NAME: &'static str = "cmdline.command-registry";
}

impl CommandRegistry {
    /// Register an entire group and let Cordis remove it with its owning scope.
    pub fn register_group(
        &self,
        scope: &ResourceGroup,
        commands: Vec<CommandSpec>,
        realm: ServiceRealm,
    ) -> Result<(), RegistryError> {
        for command in &commands {
            validate_spec(command)?;
        }
        let entries = self.entries.clone();
        let registration = scope.cancellation();
        scope
            .acquire("cli-command-registration", move || {
                let mut current = entries.lock().unwrap_or_else(|err| err.into_inner());
                for (index, command) in commands.iter().enumerate() {
                    if let Some(other) = current
                        .values()
                        .map(|entry| &entry.spec)
                        .chain(commands.iter().take(index))
                        .find(|other| conflict(command, other))
                    {
                        return Err(RegistryError::Conflict(
                            command.id.clone(),
                            other.id.clone(),
                        ));
                    }
                }
                let mut keys = Vec::new();
                keys.try_reserve(commands.len())
                    .map_err(|error| RegistryError::Scope(error.to_string()))?;
                for spec in commands {
                    keys.push(spec.id.clone());
                    current.insert(
                        spec.id.clone(),
                        RegisteredCommand {
                            spec,
                            realm,
                            registration: registration.clone(),
                        },
                    );
                }
                drop(current);
                Ok(move || async move {
                    let mut current = entries.lock().unwrap_or_else(|err| err.into_inner());
                    for key in keys {
                        if current.get(&key).is_some_and(|entry| entry.realm == realm) {
                            current.remove(&key);
                        }
                    }
                    Ok::<(), Infallible>(())
                })
            })
            .map_err(|error| match error {
                cordis_plugin_sdk::sdk::AcquireError::Setup(error) => error,
                error => RegistryError::Scope(error.to_string()),
            })?;
        Ok(())
    }

    /// Return currently registered declarations in ID order.
    pub fn list(&self) -> Vec<CommandSpec> {
        self.entries
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .values()
            .filter(|entry| !entry.registration.is_cancelled())
            .map(|entry| entry.spec.clone())
            .collect()
    }

    /// Find the declaration and generation-specific endpoint for an ID.
    pub fn find(&self, id: &str) -> Option<RegisteredCommand> {
        self.entries
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(id)
            .filter(|entry| !entry.registration.is_cancelled())
            .cloned()
    }
}

/// A registered command bound to the Realm of the original provider.
#[derive(Clone)]
pub struct RegisteredCommand {
    spec: CommandSpec,
    realm: ServiceRealm,
    registration: GenerationCancellation,
}

impl RegisteredCommand {
    /// Access the associated syntax.
    pub fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    /// Validate the intent while holding the Cordis service call guard.
    pub fn validate(
        &self,
        caller: &Context,
        intent: &CommandIntent,
    ) -> Result<Result<(), ArgumentError>, CommandError> {
        self.service(caller)?
            .call(|service, _| {
                self.check_registration()?;
                Ok(service.validate(intent))
            })
            .map_err(service_error)?
    }

    /// Execute within the lifetime of the registered service.
    pub async fn execute(
        &self,
        caller: &Context,
        intent: &CommandIntent,
    ) -> Result<CommandResult, CommandError> {
        if intent.id != self.spec.id {
            return Err(CommandError(
                "command ID does not match registered endpoint".into(),
            ));
        }
        self.service(caller)?
            .call_async(|service, trace| async move {
                self.check_registration()?;
                service.execute(trace.caller(), intent).await
            })
            .await
            .map_err(service_error)?
    }

    fn check_registration(&self) -> Result<(), CommandError> {
        if self.registration.is_cancelled() {
            return Err(CommandError(
                "command registration has been withdrawn".into(),
            ));
        }
        Ok(())
    }

    fn service(&self, caller: &Context) -> Result<Traceable<CommandGroupService>, CommandError> {
        // A command group is discovered after the CLI generation's inject phase.
        // Pin exactly the registered publication and preserve the real caller.
        let lookup = caller
            .root()
            .with_realm::<CommandGroupService>(self.realm)
            .map_err(service_error)?;
        let service = lookup.get::<CommandGroupService>().map_err(service_error)?;
        Ok(get_traceable(caller, &service.trace(lookup)))
    }
}

fn service_error(error: impl std::fmt::Display) -> CommandError {
    CommandError(format!("command service unavailable: {error}"))
}

fn valid_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn validate_spec(spec: &CommandSpec) -> Result<(), RegistryError> {
    let valid_route = match &spec.route {
        CommandRoute::Flag(names) => {
            !names.is_empty()
                && names.iter().enumerate().all(|(index, name)| {
                    !names.iter().take(index).any(|other| other == name)
                        && (name
                            .strip_prefix("--")
                            .is_some_and(|long| valid_name(long) && long != "output-format")
                            || (name.len() == 2 && name.strip_prefix('-').is_some_and(valid_name)))
                })
        }
        CommandRoute::Subcommand {
            path,
            parent_aliases,
        } => {
            matches!(path.len(), 1 | 2)
                && path.iter().all(|name| valid_name(name))
                && (path.len() == 2 || parent_aliases.is_empty())
                && parent_aliases.iter().enumerate().all(|(index, name)| {
                    valid_name(name)
                        && path.first() != Some(name)
                        && !parent_aliases.iter().take(index).any(|other| other == name)
                })
                && spec.role == CommandRole::Command
        }
        CommandRoute::Fallback => {
            spec.role == CommandRole::Command
                && spec.positionals.is_empty()
                && spec.options.is_empty()
        }
    };
    let arguments = spec
        .positionals
        .iter()
        .map(|arg| arg.name.as_str())
        .chain(spec.options.iter().map(|arg| arg.name.as_str()));
    if spec.id.is_empty()
        || !valid_route
        || !arguments.clone().enumerate().all(|(index, name)| {
            valid_name(name)
                && name != "output-format"
                && !arguments.clone().take(index).any(|other| other == name)
        })
        || spec
            .positionals
            .windows(2)
            .any(|pair| matches!(pair, [first, second] if !first.required && second.required))
    {
        return Err(RegistryError::Invalid(spec.id.clone()));
    }
    Ok(())
}

fn conflict(left: &CommandSpec, right: &CommandSpec) -> bool {
    if left.id == right.id || (left.role != CommandRole::Command && left.role == right.role) {
        return true;
    }
    match (&left.route, &right.route) {
        (CommandRoute::Flag(left), CommandRoute::Flag(right)) => {
            left.iter().any(|name| right.contains(name))
        }
        (CommandRoute::Fallback, CommandRoute::Fallback) => true,
        (
            CommandRoute::Subcommand {
                path: left,
                parent_aliases: left_aliases,
            },
            CommandRoute::Subcommand {
                path: right,
                parent_aliases: right_aliases,
            },
        ) => {
            let mut left_names = left.first().into_iter().chain(left_aliases);
            let overlaps =
                left_names.any(|name| right.first() == Some(name) || right_aliases.contains(name));
            overlaps
                && (left.first() != right.first()
                    || left.get(1).is_none()
                    || right.get(1).is_none()
                    || left.get(1) == right.get(1))
        }
        _ => false,
    }
}
