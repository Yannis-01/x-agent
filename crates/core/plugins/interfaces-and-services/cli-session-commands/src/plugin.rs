//! Cordis adapters: the host slot for the session runtime and the `sessions` / `log` commands.
use std::{convert::Infallible, io, path::PathBuf, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec, OptionSpec,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::{Value, json};

use crate::{SessionEntry, SessionHost, SessionLease, SessionService};

mod factory;
pub use factory::{Activation, Factory};

const LIST: &str = "sessions.list";
const DELETE: &str = "sessions.delete";
const LOG: &str = "log";
const SESSION: &str = "session-id";
const ALL: &str = "all";

/// Publishes the host's on-demand session runtime mount.
pub struct SessionHostPlugin;

impl Plugin for SessionHostPlugin {
    type Config = Arc<dyn SessionHost>;
    type Input = Arc<dyn SessionHost>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        SessionService::NAME
    }

    fn prepare(&self, backend: Arc<dyn SessionHost>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(SessionService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers the `sessions` command group and the `log` command.
pub struct SessionCommandGroupPlugin;

impl Plugin for SessionCommandGroupPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<CommandRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let realm = ctx.context().new_realm::<CommandGroupService>();
        ctx.with_realm::<CommandGroupService>(realm)
            .map_err(io::Error::other)?
            .provide(Arc::new(CommandGroupService::new(SessionCommands)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("session-commands")
            .map_err(io::Error::other)?;
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, specs(), realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::subcommand(LIST, &["sessions", "list"], "List sessions")
            .with_flag(ALL, "List sessions of every project"),
        CommandSpec::subcommand(DELETE, &["sessions", "delete"], "Delete one session")
            .with_positional(SESSION, "Session id", true),
        CommandSpec::subcommand(LOG, &["log"], "Package one session's log")
            .with_positional(SESSION, "Session id", true),
    ]
}

trait SpecOptions {
    fn with_flag(self, name: &str, description: &str) -> Self;
}

impl SpecOptions for CommandSpec {
    fn with_flag(mut self, name: &str, description: &str) -> Self {
        self.options.push(OptionSpec {
            name: name.into(),
            description: description.into(),
            takes_value: false,
        });
        self
    }
}

struct SessionCommands;

impl CommandGroupBackend for SessionCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        match intent.id.as_str() {
            LOG | DELETE => required(intent, SESSION, "a session id is required"),
            _ => Ok(()),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let lease = caller
                .lease_visible::<SessionService>()
                .map_err(|_| unavailable())?
                .call_async(|host| host.open())
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            let result = execute(&lease, intent).await;
            let closed = lease.close().await;
            result.and_then(|value| {
                closed
                    .map(|()| value)
                    .map_err(|error| CommandError(error.to_string()))
            })
        })
    }
}

fn unavailable() -> CommandError {
    CommandError("sessions are unavailable because the host has not mounted the runtime".into())
}

fn required(intent: &CommandIntent, name: &str, message: &str) -> Result<(), ArgumentError> {
    match intent.positionals.get(name) {
        Some(value) if !value.trim().is_empty() => Ok(()),
        _ => Err(ArgumentError(message.into())),
    }
}

async fn execute(lease: &SessionLease, intent: &CommandIntent) -> Result<CommandResult, CommandError> {
    let backend = lease.backend();
    match intent.id.as_str() {
        LIST => {
            let all = intent.options.contains_key(ALL);
            let directory = (!all).then(|| PathBuf::from("."));
            let entries = backend
                .list(all, directory.as_deref())
                .await
                .map_err(CommandError)?;
            Ok(list_result(entries))
        }
        DELETE => {
            let id = intent.positionals.get(SESSION).cloned().unwrap_or_default();
            let removed = backend.delete(&id).await.map_err(CommandError)?;
            let display = if removed {
                format!("Deleted {id}")
            } else {
                format!("{id} was not found")
            };
            Ok(CommandResult::new(
                json!({ "session_id": id, "removed": removed }),
                display,
            ))
        }
        LOG => {
            let id = intent.positionals.get(SESSION).cloned().unwrap_or_default();
            let lines = backend.read_log(&id).await.map_err(CommandError)?;
            let mut display = String::new();
            for line in &lines {
                display.push_str(line);
                display.push('\n');
            }
            Ok(CommandResult::new(
                json!({ "session_id": id, "entries": lines.len(), "log": lines }),
                display,
            ))
        }
        _ => Err(CommandError("unknown session command".into())),
    }
}

fn list_result(entries: Vec<SessionEntry>) -> CommandResult {
    let rows: Vec<Value> = entries
        .iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "title": entry.title,
                "directory": entry.directory,
                "updated_at": entry.updated_at,
                "message_count": entry.message_count,
                "file_size": entry.file_size,
            })
        })
        .collect();
    let mut display = String::new();
    for entry in &entries {
        let title = entry.title.as_deref().unwrap_or("(no title)");
        let updated = entry
            .updated_at
            .map(|value| value.to_string())
            .unwrap_or_default();
        display.push_str(&format!(
            "{}  {}  {}\n",
            entry.id, updated, title
        ));
    }
    CommandResult::new(json!({ "sessions": rows }), display)
}
