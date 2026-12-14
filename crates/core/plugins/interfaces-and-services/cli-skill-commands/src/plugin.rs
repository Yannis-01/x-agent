//! Cordis adapters: the host slot for the skill catalog and the `skills` command group.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec, OptionSpec, OptionValue,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::{Value, json};
use skill_command_contracts::ExtensionScope;

use crate::{SkillBackend, SkillLease, SkillService};

mod factory;
pub use factory::{Activation, Factory};

const LIST: &str = "skills.list";
const SHOW: &str = "skills.show";
const DELETE: &str = "skills.delete";

const SKILL: &str = "skill";
const SCOPE: &str = "scope";
const JSON: &str = "json";

/// Publishes the host's on-demand skill catalog mount.
pub struct SkillHostPlugin;

impl Plugin for SkillHostPlugin {
    type Config = Arc<dyn SkillBackend>;
    type Input = Arc<dyn SkillBackend>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        SkillService::NAME
    }

    fn prepare(&self, backend: Arc<dyn SkillBackend>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(SkillService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers the `skills` command group.
pub struct SkillCommandGroupPlugin;

impl Plugin for SkillCommandGroupPlugin {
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
            .provide(Arc::new(CommandGroupService::new(SkillCommands)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("skill-commands")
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
        CommandSpec::subcommand(LIST, &["skills", "list"], "List installed skills").with_flag(JSON),
        CommandSpec::subcommand(SHOW, &["skills", "show"], "Show one skill's definition")
            .with_positional(SKILL, "Skill name", true)
            .with_flag(JSON),
        CommandSpec::subcommand(DELETE, &["skills", "delete"], "Delete a skill")
            .with_positional(SKILL, "Skill name", true)
            .with_option(SCOPE, "Which directory to delete from", true),
    ]
}

trait SpecOptions {
    fn with_option(self, name: &str, description: &str, takes_value: bool) -> Self;
    fn with_flag(self, name: &str) -> Self;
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

    fn with_flag(mut self, name: &str) -> Self {
        self.options.push(OptionSpec {
            name: name.into(),
            description: "Print JSON instead of human-readable text".into(),
            takes_value: false,
        });
        self
    }
}

struct SkillCommands;

impl CommandGroupBackend for SkillCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        match intent.id.as_str() {
            LIST => Ok(()),
            SHOW | DELETE => required(intent, SKILL, "a skill name is required"),
            _ => Err(ArgumentError("unknown skills command".into())),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let lease = caller
                .lease_visible::<SkillService>()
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
    CommandError("skills are unavailable because the host has not mounted the catalog".into())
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

fn parse_scope(value: &str) -> Option<ExtensionScope> {
    match value.trim().to_ascii_lowercase().as_str() {
        // `global` is the reference CLI's spelling of the user scope.
        "user" | "global" => Some(ExtensionScope::User),
        "project" => Some(ExtensionScope::Project),
        "local" => Some(ExtensionScope::Local),
        _ => None,
    }
}

fn execute(lease: &SkillLease, intent: &CommandIntent) -> Result<CommandResult, CommandError> {
    let service = lease.service();
    match intent.id.as_str() {
        LIST => {
            let skills = service.list().map_err(|error| CommandError(error.to_string()))?;
            let data = json!({ "skills": skills.iter().map(summary_json).collect::<Vec<_>>() });
            let mut display = String::new();
            for skill in &skills {
                display.push_str(&format!(
                    "{}  {}  {}\n",
                    skill.name,
                    skill.scope.as_str(),
                    skill.state.as_str()
                ));
            }
            Ok(result(intent, data, display))
        }
        SHOW => {
            let name = intent.positionals.get(SKILL).cloned().unwrap_or_default();
            let skill = service
                .get(&name)
                .map_err(|error| CommandError(error.to_string()))?;
            let display = format!(
                "{}\n{}\n\n{}\n",
                skill.summary.name, skill.summary.description, skill.content
            );
            Ok(result(
                intent,
                json!({
                    "name": skill.summary.name,
                    "description": skill.summary.description,
                    "scope": skill.summary.scope.as_str(),
                    "path": skill.summary.path,
                    "content": skill.content,
                }),
                display,
            ))
        }
        DELETE => {
            let name = intent.positionals.get(SKILL).cloned().unwrap_or_default();
            let scope = text(intent, SCOPE)
                .and_then(|value| parse_scope(&value))
                .unwrap_or(ExtensionScope::User);
            let removed = service
                .remove_in_scope(&name, scope)
                .map_err(|error| CommandError(error.to_string()))?;
            let display = if removed {
                format!("Deleted {name} ({})", scope.as_str())
            } else {
                format!("{name} was not installed in {}", scope.as_str())
            };
            Ok(CommandResult::new(
                json!({ "name": name, "scope": scope.as_str(), "removed": removed }),
                display,
            ))
        }
        _ => Err(CommandError("unknown skills command".into())),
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

fn summary_json(skill: &skill_command_contracts::SkillSummary) -> Value {
    json!({
        "name": skill.name,
        "description": skill.description,
        "when_to_use": skill.when_to_use,
        "version": skill.version,
        "scope": skill.scope.as_str(),
        "state": skill.state.as_str(),
        "path": skill.path,
    })
}
