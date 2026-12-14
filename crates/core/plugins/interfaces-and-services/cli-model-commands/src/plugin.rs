//! Cordis adapters: the host slot for the model catalog and the `models` command.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec, OptionSpec, OptionValue,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::{Value, json};

use crate::{ModelHost, ModelLease, ModelProvider, ModelService};

mod factory;
pub use factory::{Activation, Factory};

const MODELS: &str = "models";
const VERBOSE: &str = "verbose";

/// The detailed listing; `models` only has this one option.
fn verbose_option() -> OptionSpec {
    OptionSpec {
        name: VERBOSE.to_owned(),
        description: "Show every model field as JSON".to_owned(),
        takes_value: false,
    }
}

/// Publishes the host's on-demand model catalog mount.
pub struct ModelHostPlugin;

impl Plugin for ModelHostPlugin {
    type Config = Arc<dyn ModelHost>;
    type Input = Arc<dyn ModelHost>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        ModelService::NAME
    }

    fn prepare(&self, backend: Arc<dyn ModelHost>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(ModelService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers the `models` command.
pub struct ModelCommandGroupPlugin;

impl Plugin for ModelCommandGroupPlugin {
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
            .provide(Arc::new(CommandGroupService::new(ModelCommands)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("model-commands")
            .map_err(io::Error::other)?;
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, specs(), realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

fn specs() -> Vec<CommandSpec> {
    let mut models = CommandSpec::subcommand(MODELS, &["models"], "List configured models");
    models.options.push(verbose_option());
    vec![models]
}

struct ModelCommands;

impl CommandGroupBackend for ModelCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        match intent.id.as_str() {
            MODELS => Ok(()),
            _ => Err(ArgumentError("unknown model command".into())),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let lease = caller
                .lease_visible::<ModelService>()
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
    CommandError("models are unavailable because the host has not mounted the catalog".into())
}

async fn execute(lease: &ModelLease, intent: &CommandIntent) -> Result<CommandResult, CommandError> {
    match intent.id.as_str() {
        MODELS => {
            let providers = lease.backend().list().await.map_err(CommandError)?;
            Ok(list_result(intent, providers))
        }
        _ => Err(CommandError("unknown model command".into())),
    }
}

fn list_result(intent: &CommandIntent, providers: Vec<ModelProvider>) -> CommandResult {
    let rows: Vec<Value> = providers
        .iter()
        .map(|provider| {
            json!({
                "id": provider.id,
                "models": provider.models,
                "default_model": provider.default_model,
                "unavailable_reason": provider.unavailable_reason,
            })
        })
        .collect();
    let data = json!({ "providers": rows });
    // `--verbose` prints the catalog document; the default stays a plain list.
    if intent.options.get(VERBOSE) == Some(&OptionValue::Present) {
        let display = serde_json::to_string_pretty(&data).unwrap_or_default();
        return CommandResult::new(data, display);
    }
    let mut display = String::new();
    for provider in &providers {
        for model in &provider.models {
            display.push_str(&format!("{}  {}\n", provider.id, model));
        }
    }
    CommandResult::new(data, display)
}
