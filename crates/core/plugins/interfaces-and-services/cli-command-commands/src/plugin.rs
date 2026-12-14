//! Cordis adapters: the host slot for the command catalog and the `command` command group.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec, OptionSpec, OptionValue,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::{Value, json};

use crate::{CommandBackend, CommandLease, CommandService};

mod factory;
pub use factory::{Activation, Factory};

const LIST: &str = "command.list";
const SHOW: &str = "command.show";
const DELETE: &str = "command.delete";

const COMMAND: &str = "command";
const JSON: &str = "json";

/// Publishes the host's on-demand command catalog mount.
pub struct CommandHostPlugin;

impl Plugin for CommandHostPlugin {
    type Config = Arc<dyn CommandBackend>;
    type Input = Arc<dyn CommandBackend>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        CommandService::NAME
    }

    fn prepare(&self, backend: Arc<dyn CommandBackend>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(CommandService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers the `command` command group; the design also spells it `cmd` or `commands`.
pub struct CommandCommandGroupPlugin;

impl Plugin for CommandCommandGroupPlugin {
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
            .provide(Arc::new(CommandGroupService::new(CommandCommands)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("command-commands")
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
        CommandSpec::subcommand(LIST, &["command", "list"], "List installed commands")
            .with_parent_alias("cmd")
            .with_parent_alias("commands")
            .with_flag(JSON),
        CommandSpec::subcommand(SHOW, &["command", "show"], "Show one command's definition")
            .with_parent_alias("cmd")
            .with_parent_alias("commands")
            .with_positional(COMMAND, "Command name", true)
            .with_flag(JSON),
        CommandSpec::subcommand(DELETE, &["command", "delete"], "Delete a command")
            .with_parent_alias("cmd")
            .with_parent_alias("commands")
            .with_positional(COMMAND, "Command name", true),
    ]
}

trait SpecOptions {
    fn with_flag(self, name: &str) -> Self;
}

impl SpecOptions for CommandSpec {
    fn with_flag(mut self, name: &str) -> Self {
        self.options.push(OptionSpec {
            name: name.into(),
            description: "Print JSON instead of human-readable text".into(),
            takes_value: false,
        });
        self
    }
}

struct CommandCommands;

impl CommandGroupBackend for CommandCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        match intent.id.as_str() {
            LIST => Ok(()),
            SHOW | DELETE => required(intent, COMMAND, "a command name is required"),
            _ => Err(ArgumentError("unknown command command".into())),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let lease = caller
                .lease_visible::<CommandService>()
                .map_err(|_| unavailable())?
                .call_async(|host| host.open())
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            let result = execute(&lease, intent);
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
    CommandError("commands are unavailable because the host has not mounted the catalog".into())
}

fn required(intent: &CommandIntent, name: &str, message: &str) -> Result<(), ArgumentError> {
    match intent.positionals.get(name) {
        Some(value) if !value.trim().is_empty() => Ok(()),
        _ => Err(ArgumentError(message.into())),
    }
}

fn execute(lease: &CommandLease, intent: &CommandIntent) -> Result<CommandResult, CommandError> {
    let service = lease.service();
    match intent.id.as_str() {
        LIST => {
            let commands = service.list().map_err(|error| CommandError(error.to_string()))?;
            let rows = commands
                .iter()
                .map(|command| {
                    json!({
                        "name": command.name,
                        "description": command.description,
                        "scope": command.scope.as_str(),
                        "path": command.path,
                    })
                })
                .collect::<Vec<_>>();
            let mut display = String::new();
            for command in &commands {
                display.push_str(&format!(
                    "{}  {}  {}\n",
                    command.name,
                    command.scope.as_str(),
                    command.description
                ));
            }
            Ok(result(intent, json!({ "commands": rows }), display))
        }
        SHOW => {
            let name = intent
                .positionals
                .get(COMMAND)
                .cloned()
                .unwrap_or_default();
            let command = service
                .get(&name)
                .map_err(|error| CommandError(error.to_string()))?;
            let body = command.content.clone();
            let display = format!(
                "{}\n{}\n\n{}\n",
                command.summary.name, command.summary.description, body
            );
            Ok(result(
                intent,
                json!({
                    "name": command.summary.name,
                    "description": command.summary.description,
                    "scope": command.summary.scope.as_str(),
                    "path": command.summary.path,
                    "content": body,
                }),
                display,
            ))
        }
        DELETE => {
            let name = intent
                .positionals
                .get(COMMAND)
                .cloned()
                .unwrap_or_default();
            let removed = service
                .remove(&name)
                .map_err(|error| CommandError(error.to_string()))?;
            let display = if removed {
                format!("Deleted {name}")
            } else {
                format!("{name} was not installed")
            };
            Ok(CommandResult::new(json!({ "name": name, "removed": removed }), display))
        }
        _ => Err(CommandError("unknown command command".into())),
    }
}

/// Text output stays human-readable unless `--json` asks for the data document.
fn result(intent: &CommandIntent, data: Value, display: String) -> CommandResult {
    match intent.options.get(JSON) {
        Some(OptionValue::Present) => {
            let display = serde_json::to_string_pretty(&data).unwrap_or_default();
            CommandResult::new(data, display)
        }
        _ => CommandResult::new(data, display),
    }
}
