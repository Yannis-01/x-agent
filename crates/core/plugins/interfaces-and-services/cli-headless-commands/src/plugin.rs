//! Cordis adapters: the host slot for headless runs and the command that prints a reply.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::json;

use crate::{HeadlessBackend, HeadlessService};

mod factory;
pub use factory::{Activation, Factory};

const PRINT: &str = "headless.print";
const PROMPT: &str = "prompt";

/// Publishes the host's headless runner.
pub struct HeadlessHostPlugin;

impl Plugin for HeadlessHostPlugin {
    type Config = Arc<dyn HeadlessBackend>;
    type Input = Arc<dyn HeadlessBackend>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        HeadlessService::NAME
    }

    fn prepare(&self, backend: Arc<dyn HeadlessBackend>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(HeadlessService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers -p/--print, which sends one prompt and prints the reply.
pub struct HeadlessCommandGroupPlugin;

impl Plugin for HeadlessCommandGroupPlugin {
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
            .provide(Arc::new(CommandGroupService::new(PrintCommand)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("headless-commands")
            .map_err(io::Error::other)?;
        let commands = vec![
            CommandSpec::flag(
                PRINT,
                &["--print", "-p"],
                "Send one prompt, print the reply and exit",
            )
            .with_positional(PROMPT, "The prompt to send", true),
        ];
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, commands, realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

/// Sends the prompt to the host and presents the reply.
struct PrintCommand;

impl CommandGroupBackend for PrintCommand {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        match (intent.id.as_str(), prompt(intent)) {
            (PRINT, true) => Ok(()),
            (PRINT, false) => Err(ArgumentError("a prompt is required after --print".into())),
            _ => Err(ArgumentError("unknown headless command".into())),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            if !prompt(intent) {
                return Err(CommandError("a prompt is required after --print".into()));
            }
            let text = intent.positionals[PROMPT].clone();
            let outcome = caller
                .lease_visible::<HeadlessService>()
                .map_err(|_| unavailable())?
                .call_async(|service| service.run(text))
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            match (outcome.reply, outcome.failure) {
                (Some(reply), _) if !reply.trim().is_empty() => {
                    Ok(CommandResult::new(json!({ "reply": reply }), reply))
                }
                (_, Some(reason)) | (None, Some(reason)) => Err(CommandError(reason)),
                _ => Err(CommandError("the run finished without a reply".into())),
            }
        })
    }
}

fn prompt(intent: &CommandIntent) -> bool {
    intent
        .positionals
        .get(PROMPT)
        .is_some_and(|prompt| !prompt.trim().is_empty())
}

fn unavailable() -> CommandError {
    CommandError("prompts cannot run because the agent runtime is not loaded".into())
}
