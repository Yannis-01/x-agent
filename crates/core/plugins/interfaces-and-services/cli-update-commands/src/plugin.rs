//! Cordis adapters: the host slot for the update facade and the `update` command.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::json;

use crate::{UpdateHost, UpdateLease, UpdateOutcome, UpdateService};

mod factory;
pub use factory::{Activation, Factory};

const UPDATE: &str = "update";
const UPDATE_FLAG: &str = "update.flag";
const UPDATE_UPGRADE: &str = "update.upgrade";

/// Publishes the host's on-demand update facade mount.
pub struct UpdateHostPlugin;

impl Plugin for UpdateHostPlugin {
    type Config = Arc<dyn UpdateHost>;
    type Input = Arc<dyn UpdateHost>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        UpdateService::NAME
    }

    fn prepare(&self, backend: Arc<dyn UpdateHost>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(UpdateService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers the `update` command; the design also spells it `--update` or `--upgrade`.
pub struct UpdateCommandGroupPlugin;

impl Plugin for UpdateCommandGroupPlugin {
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
            .provide(Arc::new(CommandGroupService::new(UpdateCommands)))
            .map_err(io::Error::other)?;
        let specs = vec![
            CommandSpec::subcommand(UPDATE, &["update"], "Check for and install updates"),
            CommandSpec::flag(UPDATE_FLAG, &["--update"], "Check for and install updates"),
            CommandSpec::flag(UPDATE_UPGRADE, &["--upgrade"], "Check for and install updates"),
        ];
        let scope = ctx
            .new_resource_group("update-commands")
            .map_err(io::Error::other)?;
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, specs, realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

struct UpdateCommands;

impl CommandGroupBackend for UpdateCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        match intent.id.as_str() {
            UPDATE | UPDATE_FLAG | UPDATE_UPGRADE => Ok(()),
            _ => Err(ArgumentError("unknown update command".into())),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let lease = caller
                .lease_visible::<UpdateService>()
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
    CommandError("updates are unavailable because the host has not mounted the facade".into())
}

async fn execute(lease: &UpdateLease, intent: &CommandIntent) -> Result<CommandResult, CommandError> {
    match intent.id.as_str() {
        UPDATE | UPDATE_FLAG | UPDATE_UPGRADE => {
            let report = lease.backend().run().await.map_err(CommandError)?;
            let outcome = match report.outcome {
                UpdateOutcome::UpToDate => "up_to_date",
                UpdateOutcome::Staged => "staged",
                UpdateOutcome::Installed => "installed",
                UpdateOutcome::NotConfigured => "not_configured",
            };
            let display = match report.outcome {
                UpdateOutcome::UpToDate => format!("Already up to date ({})", report.current_version),
                UpdateOutcome::Staged => format!(
                    "Update {} staged; it will be applied on the next start",
                    report.offered_version.as_deref().unwrap_or(""),
                ).trim().to_owned(),
                UpdateOutcome::Installed => format!(
                    "Update {} installed; it will be used on the next start",
                    report.offered_version.as_deref().unwrap_or(""),
                ).trim().to_owned(),
                UpdateOutcome::NotConfigured => {
                    "No update source is configured for this build".to_owned()
                }
            };
            Ok(CommandResult::new(
                json!({
                    "current_version": report.current_version,
                    "offered_version": report.offered_version,
                    "outcome": outcome,
                }),
                display,
            ))
        }
        _ => Err(CommandError("unknown update command".into())),
    }
}
