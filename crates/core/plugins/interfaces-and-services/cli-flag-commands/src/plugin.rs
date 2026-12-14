use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandRoute, CommandSpec, HelpRequest,
    HelpScope,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::{Value, json};

use crate::{HealthCheckBackend, HealthCheckService};

mod factory;
pub use factory::{Activation, Factory};

const VERSION: &str = "flag.version";
const HELP: &str = "flag.help";
const HEALTH_CHECK: &str = "flag.health_check";

/// Public commands that skip the product's pre-execution event.
pub const PUBLIC_COMMAND_IDS: &[&str] = &[HELP, VERSION, HEALTH_CHECK];

/// Publishes the host's health probe.
pub struct HealthCheckHostPlugin;

impl Plugin for HealthCheckHostPlugin {
    type Config = Arc<dyn HealthCheckBackend>;
    type Input = Arc<dyn HealthCheckBackend>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        HealthCheckService::NAME
    }

    fn prepare(&self, backend: Arc<dyn HealthCheckBackend>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(HealthCheckService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Product identity supplied by the executable.
#[derive(Clone)]
pub struct FlagGroupConfig {
    product: String,
    version: String,
}

impl FlagGroupConfig {
    /// Supply the product name and version shown on the command line.
    pub fn new(product: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            product: product.into(),
            version: version.into(),
        }
    }
}

/// Registers the CodeAgent version and help commands.
pub struct FlagCommandGroupPlugin;

impl Plugin for FlagCommandGroupPlugin {
    type Config = FlagGroupConfig;
    type Input = FlagGroupConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<CommandRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        let realm = ctx.context().new_realm::<CommandGroupService>();
        ctx.with_realm::<CommandGroupService>(realm)
            .map_err(io::Error::other)?
            .provide(Arc::new(CommandGroupService::new(FlagCommands(
                input.clone(),
            ))))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("flag-commands")
            .map_err(io::Error::other)?;
        let commands = vec![
            CommandSpec::flag(
                VERSION,
                &["--version", "-v", "-V"],
                "Show the product version",
            )
            .as_version(),
            CommandSpec::flag(
                HELP,
                &["--help", "-h"],
                "Show registered commands and options",
            )
            .as_help(),
            CommandSpec::flag(
                HEALTH_CHECK,
                &["--health-check"],
                "Start a disposable service and verify it becomes healthy",
            ),
        ];
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, commands, realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

struct FlagCommands(FlagGroupConfig);

impl CommandGroupBackend for FlagCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        match intent.id.as_str() {
            VERSION | HEALTH_CHECK => Ok(()),
            HELP if intent.help.is_some() => Ok(()),
            _ => Err(ArgumentError("invalid version or help request".into())),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            match intent.id.as_str() {
                VERSION => Ok(CommandResult::new(
                    json!({"version": self.0.version, "product": self.0.product}),
                    format!("{} ({})", self.0.version, self.0.product),
                )),
                HEALTH_CHECK => {
                    caller
                        .lease_visible::<HealthCheckService>()
                        .map_err(|_| CommandError("health check is unavailable".into()))?
                        .call_async(|service| service.check())
                        .await
                        .map_err(|error| CommandError(error.to_string()))?;
                    Ok(CommandResult::new(json!({"healthy": true}), "OK"))
                }
                HELP => intent
                    .help
                    .as_ref()
                    .map(help)
                    .ok_or_else(|| CommandError("missing help scope".into())),
                _ => Err(CommandError("unknown flag command".into())),
            }
        })
    }
}

fn help(request: &HelpRequest) -> CommandResult {
    let formats = request.output_formats.join("|");
    let (usage, scope) = match &request.scope {
        HelpScope::Root => ("codeagent [OPTIONS] [COMMAND]".to_owned(), &[][..]),
        HelpScope::Command(path) => (
            format!("codeagent {} [OPTIONS]", path.join(" ")),
            path.as_slice(),
        ),
    };
    let mut commands = request.commands.iter().filter(|spec| {
        scope.is_empty() || matches!(&spec.route, CommandRoute::Subcommand { path, .. } if path.starts_with(scope))
    }).collect::<Vec<_>>();
    commands.sort_by(|left, right| {
        route_label(left)
            .cmp(&route_label(right))
            .then_with(|| left.id.cmp(&right.id))
    });
    let mut display = format!(
        "Usage: {usage}\n\nOptions:\n  --output-format <{formats}>  Select output format\n"
    );
    // These launcher options are consumed before dispatch, including for the
    // terminal fallback, whose command spec cannot declare options.
    let mut launch_options = Vec::new();
    if scope.is_empty() {
        use std::fmt::Write as _;
        for (name, value, description) in [
            (
                "settings",
                "file|json",
                "Override settings for this local TUI or --print invocation (private Core)",
            ),
            (
                "setting-sources",
                "list",
                "Select file layers: user,userLocalSettings,additionalSettings,project,local",
            ),
        ] {
            let _ = writeln!(display, "  --{name} <{value}>  {description}");
            launch_options
                .push(json!({"name": name, "description": description, "takes_value": true}));
        }
    }
    let data = commands
        .into_iter()
        .map(|command| help_entry(command, &mut display))
        .collect::<Vec<_>>();
    let mut result =
        json!({"usage": usage, "commands": data, "output_formats": request.output_formats});
    if !launch_options.is_empty() {
        result["launch_options"] = Value::Array(launch_options);
    }
    CommandResult::new(result, display)
}

fn route_label(spec: &CommandSpec) -> String {
    match &spec.route {
        CommandRoute::Flag(flags) => flags.join(", "),
        CommandRoute::Subcommand { path, .. } => path.join(" "),
        CommandRoute::Fallback => "[ARGS]".into(),
    }
}

fn help_entry(spec: &CommandSpec, display: &mut String) -> Value {
    use std::fmt::Write as _;

    let label = route_label(spec);
    let _ = write!(display, "  {label}");
    for arg in &spec.positionals {
        if arg.required {
            let _ = write!(display, " <{}>", arg.name);
        } else {
            let _ = write!(display, " [{}]", arg.name);
        }
    }
    let _ = writeln!(display, "  {}", spec.description);
    for option in &spec.options {
        let value = if option.takes_value { " <VALUE>" } else { "" };
        let _ = writeln!(
            display,
            "    --{}{value}  {}",
            option.name, option.description
        );
    }
    let (path, aliases): (&[String], &[String]) = match &spec.route {
        CommandRoute::Flag(flags) => (
            flags.get(..1).unwrap_or_default(),
            flags.get(1..).unwrap_or_default(),
        ),
        CommandRoute::Subcommand {
            path,
            parent_aliases,
        } => (path.as_slice(), parent_aliases.as_slice()),
        CommandRoute::Fallback => (&[], &[]),
    };
    json!({
        "id": spec.id, "path": path, "aliases": aliases, "description": spec.description,
        "positionals": spec.positionals.iter().map(|arg| json!({
            "name": arg.name, "description": arg.description, "required": arg.required,
        })).collect::<Vec<_>>(),
        "options": spec.options.iter().map(|option| json!({
            "name": option.name, "description": option.description, "takes_value": option.takes_value,
        })).collect::<Vec<_>>(),
    })
}
