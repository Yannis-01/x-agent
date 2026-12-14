//! Cordis adapters: the host slot for the agent catalog and the `agents` command group.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec, OptionSpec, OptionValue,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::{Value, json};
use subagent_management_contracts::{AgentFields, AgentSource};

use crate::{AgentBackend, AgentLease, AgentService};

mod factory;
pub use factory::{Activation, Factory};

const LIST: &str = "agents.list";
const SHOW: &str = "agents.show";
const ADD: &str = "agents.add";
const DELETE: &str = "agents.delete";

const AGENT: &str = "agent";
const SCOPE: &str = "scope";
const DESCRIPTION: &str = "description";
const SYSTEM_PROMPT: &str = "system-prompt";
const TOOLS: &str = "tools";
const MODEL: &str = "model";
const COLOR: &str = "color";

/// Publishes the host's on-demand agent catalog mount.
pub struct AgentHostPlugin;

impl Plugin for AgentHostPlugin {
    type Config = Arc<dyn AgentBackend>;
    type Input = Arc<dyn AgentBackend>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        AgentService::NAME
    }

    fn prepare(&self, backend: Arc<dyn AgentBackend>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(AgentService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers the `agents` command group.
pub struct AgentCommandGroupPlugin;

impl Plugin for AgentCommandGroupPlugin {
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
            .provide(Arc::new(CommandGroupService::new(AgentCommands)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("agent-commands")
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
        CommandSpec::subcommand(LIST, &["agents", "list"], "List installed agents"),
        CommandSpec::subcommand(SHOW, &["agents", "show"], "Show one agent's definition")
            .with_positional(AGENT, "Agent name", true),
        CommandSpec::subcommand(ADD, &["agents", "add"], "Create an agent definition")
            .with_positional(AGENT, "Agent name", true)
            .with_option(SCOPE, "Where to write: project or user", true)
            .with_option(DESCRIPTION, "What the agent does", true)
            .with_option(SYSTEM_PROMPT, "System prompt of the agent", true)
            .with_option(TOOLS, "Comma-separated tool allowlist", true)
            .with_option(MODEL, "Model identifier, or inherit", true)
            .with_option(COLOR, "Display color", true),
        CommandSpec::subcommand(DELETE, &["agents", "delete"], "Delete an agent definition")
            .with_positional(AGENT, "Agent name", true)
            .with_option(SCOPE, "Which directory to delete from", true),
    ]
}

trait SpecOptions {
    fn with_option(self, name: &str, description: &str, takes_value: bool) -> Self;
}

impl SpecOptions for CommandSpec {
    fn with_option(mut self, name: &str, description: &str, takes_value: bool) -> Self {
        self.options.push(OptionSpec {
            name: name.into(),
            description: description.into(),
            takes_value,
        });
        self
    }
}

struct AgentCommands;

impl CommandGroupBackend for AgentCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        if let Some(scope) = text(intent, SCOPE) {
            if parse_scope(&scope).is_none() {
                return Err(ArgumentError("scope must be project or user".into()));
            }
        }
        match intent.id.as_str() {
            LIST => Ok(()),
            SHOW | DELETE => required(intent, AGENT, "an agent name is required"),
            ADD => required(intent, AGENT, "an agent name is required").and_then(|()| {
                if text(intent, DESCRIPTION).is_none() || text(intent, SYSTEM_PROMPT).is_none() {
                    Err(ArgumentError(
                        "an agent definition needs --description and --system-prompt".into(),
                    ))
                } else {
                    Ok(())
                }
            }),
            _ => Err(ArgumentError("unknown agents command".into())),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let lease = caller
                .lease_visible::<AgentService>()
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
    CommandError("agents are unavailable because the host has not mounted the catalog".into())
}

fn text(intent: &CommandIntent, name: &str) -> Option<String> {
    match intent.options.get(name) {
        Some(OptionValue::Text(value)) => Some(value.clone()),
        _ => None,
    }
}

fn required(intent: &CommandIntent, name: &str, message: &str) -> Result<(), ArgumentError> {
    match intent.positionals.get(name) {
        Some(value) if !value.trim().is_empty() => Ok(()),
        _ => Err(ArgumentError(message.into())),
    }
}

fn parse_scope(value: &str) -> Option<AgentSource> {
    match value.trim().to_ascii_lowercase().as_str() {
        "project" => Some(AgentSource::Project),
        "user" => Some(AgentSource::User),
        _ => None,
    }
}

fn execute(lease: &AgentLease, intent: &CommandIntent) -> Result<CommandResult, CommandError> {
    let service = lease.service();
    match intent.id.as_str() {
        LIST => {
            let agents = service.list().map_err(|error| CommandError(error.to_string()))?;
            let rows = agents.iter().map(definition_json).collect::<Vec<_>>();
            let mut display = String::new();
            for agent in &agents {
                display.push_str(&format!(
                    "{}  {}  {}\n",
                    agent.name,
                    agent.source.as_str(),
                    agent.description
                ));
            }
            Ok(CommandResult::new(json!({ "agents": rows }), display))
        }
        SHOW => {
            let name = intent.positionals.get(AGENT).cloned().unwrap_or_default();
            let agent = service
                .get(&name)
                .map_err(|error| CommandError(error.to_string()))?;
            let display = format!(
                "{}  {}  {}\n\n{}\n",
                agent.name,
                agent.source.as_str(),
                agent.description,
                agent.system_prompt
            );
            Ok(CommandResult::new(definition_json(&agent), display))
        }
        ADD => {
            let name = intent.positionals.get(AGENT).cloned().unwrap_or_default();
            let source = text(intent, SCOPE)
                .and_then(|value| parse_scope(&value))
                .unwrap_or(AgentSource::User);
            let fields = AgentFields {
                description: text(intent, DESCRIPTION),
                system_prompt: text(intent, SYSTEM_PROMPT),
                tools: text(intent, TOOLS).map(|value| {
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|tool| !tool.is_empty())
                        .map(str::to_owned)
                        .collect()
                }),
                model: text(intent, MODEL),
                color: text(intent, COLOR),
            };
            let agent = service
                .create(source, &name, &fields)
                .map_err(|error| CommandError(error.to_string()))?;
            let display = format!("Created {} ({})", agent.name, agent.source.as_str());
            Ok(CommandResult::new(definition_json(&agent), display))
        }
        DELETE => {
            let name = intent.positionals.get(AGENT).cloned().unwrap_or_default();
            let source = text(intent, SCOPE)
                .and_then(|value| parse_scope(&value))
                .unwrap_or(AgentSource::User);
            let agent = service
                .remove(source, &name)
                .map_err(|error| CommandError(error.to_string()))?;
            let display = format!("Deleted {} ({})", agent.name, agent.source.as_str());
            Ok(CommandResult::new(definition_json(&agent), display))
        }
        _ => Err(CommandError("unknown agents command".into())),
    }
}

fn definition_json(agent: &subagent_management_contracts::AgentDefinition) -> Value {
    json!({
        "name": agent.name,
        "description": agent.description,
        "source": agent.source.as_str(),
        "path": agent.path,
        "system_prompt": agent.system_prompt,
        "config": {
            "tools": agent.config.tools,
            "model": agent.config.model,
            "color": agent.config.color,
        },
    })
}
