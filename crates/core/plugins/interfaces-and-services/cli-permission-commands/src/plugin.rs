//! Cordis adapters: the host slot for permission data and the `permission` command group.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec, OptionSpec, OptionValue,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::json;

use crate::{
    Behavior, ModeInfo, PermissionBackend, PermissionReply, PermissionRequest, PermissionService,
    RuleItem, RuleOrigin, RuleRef,
};

mod factory;
pub use factory::{Activation, Factory};

const MODES: &str = "permission.modes";
const RULES: &str = "permission.rules";
const ADD_RULE: &str = "permission.add_rule";
const DELETE_RULE: &str = "permission.delete_rule";
const BEHAVIOR: &str = "behavior";
const CONTENT: &str = "content";
const DIRECTORY: &str = "directory";
const SESSION: &str = "session";
const SOURCE: &str = "source";
const TOOL: &str = "tool";

/// Publishes the host's permission backend for the `permission` commands.
pub struct PermissionHostPlugin;

impl Plugin for PermissionHostPlugin {
    type Config = Arc<dyn PermissionBackend>;
    type Input = Arc<dyn PermissionBackend>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PermissionService::NAME
    }

    fn prepare(&self, backend: Arc<dyn PermissionBackend>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(PermissionService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers the commands that read and change permission modes and rules.
pub struct PermissionCommandGroupPlugin;

impl Plugin for PermissionCommandGroupPlugin {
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
            .provide(Arc::new(CommandGroupService::new(PermissionCommands)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("permission-commands")
            .map_err(io::Error::other)?;
        let directory = || {
            option(
                DIRECTORY,
                "Project directory the configuration belongs to",
                true,
            )
        };
        let rule_options = || {
            vec![
                option(TOOL, "Tool name, for example Bash", true),
                option(CONTENT, "Rule content, for example 'git status'", true),
                option(BEHAVIOR, "Rule behavior: allow, deny or ask", true),
                option(
                    SOURCE,
                    "Configuration file to change: user, project or local",
                    true,
                ),
                directory(),
            ]
        };
        let commands = vec![
            command(
                MODES,
                &["permission", "modes"],
                "List the available permission modes",
            )
            .with_options(vec![
                option(SESSION, "Session whose state should be reflected", true),
                directory(),
            ]),
            command(
                RULES,
                &["permission", "rules"],
                "List the permission rules kept in configuration files",
            )
            .with_options(vec![
                option(BEHAVIOR, "Only list rules with this behavior", true),
                directory(),
            ]),
            command(
                ADD_RULE,
                &["permission", "add-rule"],
                "Append a permission rule to a configuration file",
            )
            .with_options(rule_options()),
            command(
                DELETE_RULE,
                &["permission", "delete-rule"],
                "Remove a permission rule from a configuration file",
            )
            .with_options(rule_options()),
        ];
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, commands, realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

fn command(id: &str, path: &[&str], description: &str) -> CommandSpec {
    CommandSpec::subcommand(id, path, description)
}

trait WithOptions {
    fn with_options(self, options: Vec<OptionSpec>) -> Self;
}

impl WithOptions for CommandSpec {
    fn with_options(mut self, options: Vec<OptionSpec>) -> Self {
        self.options = options;
        self
    }
}

fn option(name: &str, description: &str, takes_value: bool) -> OptionSpec {
    OptionSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        takes_value,
    }
}

/// Checks each invocation and sends it to the host's permission backend.
struct PermissionCommands;

impl CommandGroupBackend for PermissionCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        request(intent).map(|_| ())
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let request = request(intent).map_err(|error| CommandError(error.0))?;
            let reply = caller
                .lease_visible::<PermissionService>()
                .map_err(|_| unavailable())?
                .call_async(|service| service.execute(request))
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            Ok(result(&reply))
        })
    }
}

fn value<'a>(intent: &'a CommandIntent, name: &str) -> Result<Option<&'a str>, ArgumentError> {
    match intent.options.get(name) {
        None => Ok(None),
        Some(OptionValue::Text(value)) => Ok(Some(value.as_str())),
        Some(OptionValue::Present) => Err(ArgumentError(format!("--{name} requires a value"))),
    }
}

fn text<'a>(intent: &'a CommandIntent, name: &str, what: &str) -> Result<&'a str, ArgumentError> {
    value(intent, name)?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ArgumentError(format!("{what} is required")))
}

fn behavior(intent: &CommandIntent) -> Result<Option<Behavior>, ArgumentError> {
    let Some(value) = value(intent, BEHAVIOR)? else {
        return Ok(None);
    };
    Behavior::parse(value.trim())
        .map(Some)
        .ok_or_else(|| ArgumentError("--behavior must be allow, deny or ask".into()))
}

fn origin(intent: &CommandIntent) -> Result<RuleOrigin, ArgumentError> {
    value(intent, SOURCE)?
        .map(|value| {
            RuleOrigin::parse(value.trim())
                .ok_or_else(|| ArgumentError("--source must be user, project or local".into()))
        })
        .transpose()
        .map(|origin| origin.unwrap_or_default())
}

fn rule(intent: &CommandIntent) -> Result<RuleRef, ArgumentError> {
    Ok(RuleRef {
        behavior: behavior(intent)?
            .ok_or_else(|| ArgumentError("--behavior is required".into()))?,
        tool: text(intent, TOOL, "--tool")?.to_owned(),
        content: value(intent, CONTENT)?
            .map(str::trim)
            .filter(|content| !content.is_empty())
            .map(str::to_owned),
    })
}

fn directory(intent: &CommandIntent) -> Result<Option<String>, ArgumentError> {
    Ok(value(intent, DIRECTORY)?
        .map(str::trim)
        .filter(|directory| !directory.is_empty())
        .map(str::to_owned))
}

fn request(intent: &CommandIntent) -> Result<PermissionRequest, ArgumentError> {
    match intent.id.as_str() {
        MODES => Ok(PermissionRequest::Modes {
            session_id: value(intent, SESSION)?
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            directory: directory(intent)?,
        }),
        RULES => Ok(PermissionRequest::Rules {
            directory: directory(intent)?,
            behavior: behavior(intent)?,
        }),
        ADD_RULE | DELETE_RULE => {
            let (origin, rule, directory) = (origin(intent)?, rule(intent)?, directory(intent)?);
            Ok(if intent.id == ADD_RULE {
                PermissionRequest::AddRule {
                    origin,
                    rule,
                    directory,
                }
            } else {
                PermissionRequest::DeleteRule {
                    origin,
                    rule,
                    directory,
                }
            })
        }
        _ => Err(ArgumentError("unknown permission command".into())),
    }
}

fn unavailable() -> CommandError {
    CommandError(
        "permission data is unavailable because the permission plugin is not loaded".into(),
    )
}

fn result(reply: &PermissionReply) -> CommandResult {
    let (data, display) = match reply {
        PermissionReply::Modes { modes } => {
            let data = modes.iter().map(mode_data).collect::<Vec<_>>();
            let display = modes
                .iter()
                .map(|mode| format!("{}  {}", mode.mode, mode.label))
                .collect::<Vec<_>>()
                .join("\n");
            (json!({ "modes": data }), display)
        }
        PermissionReply::Rules { rules } => {
            let data = rules.iter().map(rule_data).collect::<Vec<_>>();
            let display = if rules.is_empty() {
                "No permission rules found.".to_owned()
            } else {
                rules
                    .iter()
                    .map(|rule| {
                        let access = if rule.editable { "" } else { "  (read-only)" };
                        format!(
                            "{:<5} {}  {}{}",
                            rule.behavior_name(),
                            rule.raw_rule,
                            rule.source,
                            access
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (json!({ "rules": data }), display)
        }
        PermissionReply::Added { rule } => (
            json!({ "rule": rule_data(rule) }),
            format!("Added {}", rule.raw_rule),
        ),
        PermissionReply::Deleted { raw_rule } => {
            (json!({ "rule": raw_rule }), format!("Deleted {raw_rule}"))
        }
    };
    CommandResult::new(data, display)
}

fn mode_data(mode: &ModeInfo) -> serde_json::Value {
    json!({ "mode": mode.mode, "label": mode.label })
}

fn rule_data(rule: &RuleItem) -> serde_json::Value {
    serde_json::to_value(rule).unwrap_or(json!(null))
}

trait BehaviorName {
    fn behavior_name(&self) -> &'static str;
}

impl BehaviorName for RuleItem {
    fn behavior_name(&self) -> &'static str {
        match self.behavior {
            Behavior::Allow => "allow",
            Behavior::Deny => "deny",
            Behavior::Ask => "ask",
        }
    }
}
