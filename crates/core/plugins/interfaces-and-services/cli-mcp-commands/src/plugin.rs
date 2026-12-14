//! Cordis adapters: the host slot for the MCP client and the `mcp` command group.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec, OptionSpec, OptionValue,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use mcp_contracts::{McpAddRequest, McpAddSource, McpScope, McpTransportConfig};
use serde_json::{Value, json};

use crate::{McpBackend, McpLease, McpService};

mod factory;
pub use factory::{Activation, Factory};

const LIST: &str = "mcp.list";
const GET: &str = "mcp.get";
const ADD: &str = "mcp.add";
const REMOVE: &str = "mcp.remove";
const ADD_JSON: &str = "mcp.add_json";
const REFRESH: &str = "mcp.refresh";

const NAME: &str = "name";
const MCP_ID: &str = "mcp-id";
const JSON: &str = "json";
const SCOPE: &str = "scope";
const VERSION: &str = "version";

/// Publishes the host's on-demand MCP mount.
pub struct McpHostPlugin;

impl Plugin for McpHostPlugin {
    type Config = Arc<dyn McpBackend>;
    type Input = Arc<dyn McpBackend>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        McpService::NAME
    }

    fn prepare(&self, backend: Arc<dyn McpBackend>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(McpService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers the `mcp` command group.
pub struct McpCommandGroupPlugin;

impl Plugin for McpCommandGroupPlugin {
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
            .provide(Arc::new(CommandGroupService::new(McpCommands)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("mcp-commands")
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
        CommandSpec::subcommand(LIST, &["mcp", "list"], "List configured MCP servers"),
        CommandSpec::subcommand(GET, &["mcp", "get"], "Show one MCP server's status and tools")
            .with_positional(NAME, "Server name", true),
        CommandSpec::subcommand(
            ADD,
            &["mcp", "add"],
            "Add an MCP server from a marketplace and connect it",
        )
        .with_positional(MCP_ID, "Marketplace entry of the server", true)
        .with_option(VERSION, "Version to install", true)
        .with_option(SCOPE, "Configuration scope: local, project or user", true),
        CommandSpec::subcommand(REMOVE, &["mcp", "remove"], "Remove an MCP server")
            .with_positional(NAME, "Server name", true)
            .with_option(SCOPE, "Configuration scope: local, project or user", true),
        CommandSpec::subcommand(
            ADD_JSON,
            &["mcp", "add-json"],
            "Add an MCP server from a JSON transport definition",
        )
        .with_positional(NAME, "Server name", true)
        .with_positional(JSON, "JSON transport definition", true)
        .with_option(SCOPE, "Configuration scope: local, project or user", true),
        CommandSpec::subcommand(REFRESH, &["mcp", "refresh"], "Reconnect every MCP server and refresh its tools"),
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

struct McpCommands;

impl CommandGroupBackend for McpCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        if let Some(scope) = text(intent, SCOPE) {
            if parse_scope(&scope).is_none() {
                return Err(ArgumentError("scope must be local, project or user".into()));
            }
        }
        match intent.id.as_str() {
            LIST | REFRESH => Ok(()),
            GET | REMOVE => required(intent, NAME, "a server name is required"),
            ADD => required(intent, MCP_ID, "a marketplace entry is required"),
            ADD_JSON => required(intent, NAME, "a server name is required")
                .and_then(|()| required(intent, JSON, "a JSON transport definition is required"))
                .and_then(|()| {
                    serde_json::from_str::<McpTransportConfig>(intent.positionals.get(JSON).unwrap())
                        .map(|_| ())
                        .map_err(|_| ArgumentError("json must be an MCP transport definition".into()))
                }),
            _ => Err(ArgumentError("unknown mcp command".into())),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let lease = caller
                .lease_visible::<McpService>()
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
    CommandError("mcp is unavailable because the host has not mounted it".into())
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

fn parse_scope(value: &str) -> Option<McpScope> {
    match value.trim().to_ascii_lowercase().as_str() {
        "local" => Some(McpScope::Local),
        "project" => Some(McpScope::Project),
        "user" => Some(McpScope::User),
        _ => None,
    }
}

async fn execute(lease: &McpLease, intent: &CommandIntent) -> Result<CommandResult, CommandError> {
    let service = lease.service();
    match intent.id.as_str() {
        LIST => {
            let servers = service.servers().await.map_err(|error| CommandError(error.to_string()))?;
            let rows = servers.iter().map(status_json).collect::<Vec<_>>();
            let mut display = String::new();
            for server in &servers {
                display.push_str(&format!(
                    "{}  {}  {}\n",
                    server.name,
                    server.state.as_str(),
                    server.scope.as_str()
                ));
            }
            Ok(CommandResult::new(json!({ "servers": rows }), display))
        }
        GET => {
            let name = intent.positionals.get(NAME).cloned().unwrap_or_default();
            let servers = service.servers().await.map_err(|error| CommandError(error.to_string()))?;
            let server = servers
                .into_iter()
                .find(|server| server.name == name)
                .ok_or_else(|| CommandError(format!("{name} is not configured")))?;
            let mut display = format!(
                "{}  {}  {}\n",
                server.name,
                server.state.as_str(),
                server.scope.as_str()
            );
            if let Some(error) = &server.error {
                display.push_str(&format!("error: {error}\n"));
            }
            for tool in &server.tools {
                display.push_str(&format!("  {}\n", tool.name));
            }
            Ok(CommandResult::new(status_json(&server), display))
        }
        ADD => {
            let mcp_id = intent.positionals.get(MCP_ID).cloned().unwrap_or_default();
            let outcome = service
                .add(McpAddRequest {
                    name: mcp_id.clone(),
                    source: McpAddSource::Market {
                        mcp_id,
                        version: text(intent, VERSION),
                    },
                    scope: text(intent, SCOPE).and_then(|value| parse_scope(&value)),
                    overwrite: true,
                    persist: true,
                    session_id: None,
                })
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            Ok(added(&outcome))
        }
        ADD_JSON => {
            let name = intent.positionals.get(NAME).cloned().unwrap_or_default();
            let definition = intent.positionals.get(JSON).cloned().unwrap_or_default();
            let transport = serde_json::from_str::<McpTransportConfig>(&definition)
                .map_err(|error| CommandError(error.to_string()))?;
            let outcome = service
                .add(McpAddRequest {
                    name,
                    source: McpAddSource::Config {
                        transport,
                        tool_overrides: Vec::new(),
                    },
                    scope: text(intent, SCOPE).and_then(|value| parse_scope(&value)),
                    overwrite: true,
                    persist: true,
                    session_id: None,
                })
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            Ok(added(&outcome))
        }
        REMOVE => {
            let name = intent.positionals.get(NAME).cloned().unwrap_or_default();
            let removed = service
                .remove(&name, text(intent, SCOPE).and_then(|value| parse_scope(&value)))
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            let data = json!({
                "name": removed.name,
                "scope": removed.scope.as_str(),
                "config_path": removed.config_path,
            });
            let display = format!("Removed {} ({})", removed.name, removed.scope.as_str());
            Ok(CommandResult::new(data, display))
        }
        REFRESH => {
            let servers = service.servers().await.map_err(|error| CommandError(error.to_string()))?;
            let mut rows = Vec::new();
            let mut display = String::new();
            for server in servers {
                let status = service
                    .connect(&server.name)
                    .await
                    .map_err(|error| CommandError(error.to_string()))?;
                let tools = service
                    .refresh_tools(&server.name)
                    .await
                    .unwrap_or_default();
                display.push_str(&format!(
                    "{}  {}  {} tools\n",
                    status.name,
                    status.state.as_str(),
                    tools.len()
                ));
                rows.push(status_json(&status));
            }
            Ok(CommandResult::new(json!({ "servers": rows }), display))
        }
        _ => Err(CommandError("unknown mcp command".into())),
    }
}

fn added(outcome: &mcp_contracts::McpAddOutcome) -> CommandResult {
    let display = format!(
        "Added {}  {}  {}",
        outcome.status.name,
        outcome.status.state.as_str(),
        outcome.status.scope.as_str()
    );
    CommandResult::new(
        json!({ "status": status_json(&outcome.status), "existed": outcome.existed }),
        display,
    )
}

fn status_json(status: &mcp_contracts::McpServerStatus) -> Value {
    json!({
        "name": status.name,
        "state": status.state.as_str(),
        "error": status.error,
        "scope": status.scope.as_str(),
        "transport": status.transport.map(|transport| transport.as_str()),
        "config_path": status.config_path,
        "tools": status.tools.iter().map(|tool| json!({
            "name": tool.name,
            "description": tool.description,
            "read_only": tool.read_only,
        })).collect::<Vec<_>>(),
        "authenticated": status.authenticated,
    })
}
