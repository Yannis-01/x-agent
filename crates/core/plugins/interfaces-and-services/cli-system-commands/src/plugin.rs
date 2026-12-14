//! Cordis adapter that registers `generate` and exports the OpenAPI specification.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec, OptionSpec, OptionValue,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext};
use serde_json::{Value, json};

mod factory;
pub use factory::{Activation, Factory};

/// Identity of the registered generate command.
pub const COMMAND_ID: &str = "generate";

const OUTPUT: &str = "output";

/// Registers the command that writes the OpenAPI specification.
pub struct GenerateCommandGroupPlugin;

impl Plugin for GenerateCommandGroupPlugin {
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
            .provide(Arc::new(CommandGroupService::new(GenerateCommand)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("generate-command")
            .map_err(io::Error::other)?;
        let mut command = CommandSpec::subcommand(
            COMMAND_ID,
            &["generate"],
            "Write the OpenAPI specification of this build",
        );
        command.options = vec![OptionSpec {
            name: OUTPUT.to_owned(),
            description: "File to write; the specification is printed when omitted".to_owned(),
            takes_value: true,
        }];
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, vec![command], realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

/// Exports the specification through `core_openapi`.
struct GenerateCommand;

impl CommandGroupBackend for GenerateCommand {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        if intent.id != COMMAND_ID {
            return Err(ArgumentError("unknown system command".into()));
        }
        match intent.options.get(OUTPUT) {
            None | Some(OptionValue::Text(_)) => Ok(()),
            Some(OptionValue::Present) => Err(ArgumentError("--output requires a value".into())),
        }
    }

    fn execute<'a>(&'a self, _: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let specification = core_openapi::export_openapi(core_openapi::Version::V2)
                .map_err(|error| CommandError(error.to_string()))?;
            let output = match intent.options.get(OUTPUT) {
                Some(OptionValue::Text(path)) => Some(std::path::PathBuf::from(path)),
                _ => None,
            };
            let Some(path) = output else {
                let display = pretty(&specification)?;
                return Ok(CommandResult::new(specification, display));
            };
            std::fs::write(&path, pretty(&specification)?).map_err(|error| {
                CommandError(format!("cannot write {}: {error}", path.display()))
            })?;
            Ok(CommandResult::new(
                json!({ "output": path.to_string_lossy() }),
                format!("Wrote {}", path.display()),
            ))
        })
    }
}

fn pretty(value: &Value) -> Result<String, CommandError> {
    serde_json::to_string_pretty(value).map_err(|error| CommandError(error.to_string()))
}

