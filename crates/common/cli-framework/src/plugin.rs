//! Cordis adapter for CLI command orchestration.

use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    AppExit, AppReady, ArgumentError, BeforeExecuteDecision, CmdlineArgs, CommandBeforeExecuteArgs,
    CommandBeforeExecuteEvent, CommandDispatchEvent, CommandError, CommandInvocation,
    CommandNormalizeEvent, CommandRegistry, CommandResult, CommandRole, ReadyStatus,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext};

use crate::output::BeforeExecuteConsole;
use crate::{InvocationParser, Output, OutputFormat, ParsedInvocation};

/// Host settings for the CLI plugin.
#[derive(Clone)]
pub struct CliConfig {
    output: Arc<Output>,
    default_format: OutputFormat,
    before_execute_exemptions: &'static [&'static str],
}

impl CliConfig {
    /// Configure the CLI with its output writers and a text default.
    pub fn new(output: Output) -> Self {
        Self {
            output: Arc::new(output),
            default_format: OutputFormat::Text,
            before_execute_exemptions: &[],
        }
    }

    /// Select the default output format for this application.
    pub fn with_default_format(mut self, default: OutputFormat) -> Self {
        self.default_format = default;
        self
    }

    /// Select the host's public help and version IDs that skip the pre-execution event.
    pub fn with_before_execute_exemptions(mut self, ids: &'static [&'static str]) -> Self {
        self.before_execute_exemptions = ids;
        self
    }
}

/// Publishes the registry and runs one command after host readiness.
pub struct CliPlugin;

impl Plugin for CliPlugin {
    type Config = CliConfig;
    type Input = CliConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "cli-framework"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<CmdlineArgs>()
            .require::<AppReady>()
            .require::<AppExit>()
    }

    async fn apply(&self, ctx: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        let readiness = ctx.get::<AppReady>().map_err(io::Error::other)?;
        let exit = ctx.get::<AppExit>().map_err(io::Error::other)?;
        let args = ctx.get::<CmdlineArgs>().map_err(io::Error::other)?;
        let registry = Arc::new(CommandRegistry::default());
        ctx.provide(registry.clone()).map_err(io::Error::other)?;
        let config = input.clone();
        let context = ctx.context().clone();
        ctx.spawn_task(async move {
            let ready = readiness
                .call_async(|lease, _| async move {
                    lease.call_async(|readiness| readiness.wait()).await
                })
                .await;
            if !matches!(ready, Ok(ReadyStatus::Ready)) {
                return;
            }
            let default = config.default_format;
            let parsed = args.call(|args, _| {
                InvocationParser::parse(args.as_slice(), &registry.list(), default)
            });
            let (format, outcome) = match parsed {
                Ok(Ok(parsed)) => (
                    parsed.format,
                    execute(context, registry, parsed, &config).await,
                ),
                Ok(Err(error)) => (error.format, Err(Failure::Arguments(error.error))),
                Err(error) => (default, Err(run_error(error))),
            };
            let code = present(&config.output, format, outcome);
            if let Err(error) = exit.call(|exit, _| exit.request(code)) {
                let _diagnostic = config
                    .output
                    .diagnose_output_failure(&io::Error::other(error));
            }
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}

enum Failure {
    Arguments(ArgumentError),
    Aborted(String),
    Runtime(CommandError),
}

fn run_error(error: impl std::fmt::Display) -> Failure {
    Failure::Runtime(CommandError(error.to_string()))
}

async fn execute(
    caller: Context,
    registry: Arc<CommandRegistry>,
    parsed: ParsedInvocation,
    config: &CliConfig,
) -> Result<(String, CommandResult), Failure> {
    let normalized = caller
        .waterfall::<CommandNormalizeEvent, _, _>(parsed.intent, |intent| async { Ok(Ok(intent)) })
        .await
        .map_err(run_error)?
        .map_err(Failure::Arguments)?;
    let entry = registry.find(&normalized.id).ok_or_else(|| {
        Failure::Arguments(ArgumentError(format!("unknown command {}", normalized.id)))
    })?;
    InvocationParser::validate(entry.spec(), &normalized).map_err(Failure::Arguments)?;
    entry
        .validate(&caller, &normalized)
        .map_err(Failure::Runtime)?
        .map_err(Failure::Arguments)?;

    let invocation = Arc::new(CommandInvocation::new(normalized));
    let spec = entry.spec();
    let exempt = matches!(spec.role, CommandRole::Help | CommandRole::Version)
        && config.before_execute_exemptions.contains(&spec.id.as_str());
    if !exempt {
        let console = BeforeExecuteConsole {
            output: config.output.clone(),
            format: parsed.format,
        };
        run_before_execute(&caller, invocation.clone(), console).await?;
    }

    let checked = invocation.clone();
    let caller_for_execution = caller.clone();
    let result = caller
        .waterfall::<CommandDispatchEvent, _, _>(invocation.clone(), move |supplied| {
            let entry = entry.clone();
            let checked = checked.clone();
            let context = caller_for_execution.clone();
            async move {
                if !Arc::ptr_eq(&checked, &supplied) {
                    return Ok(Err(CommandError(
                        "the prepared command invocation was replaced".into(),
                    )));
                }
                Ok(entry.execute(&context, checked.intent()).await)
            }
        })
        .await
        .map_err(run_error)?
        .map_err(Failure::Runtime)?;
    Ok((invocation.intent().id.clone(), result))
}

async fn run_before_execute(
    caller: &Context,
    invocation: Arc<CommandInvocation>,
    console: BeforeExecuteConsole,
) -> Result<(), Failure> {
    let args = Arc::new(CommandBeforeExecuteArgs::new(invocation, console));
    let checked = args.clone();
    let decision = caller
        .waterfall::<CommandBeforeExecuteEvent, _, _>(args, move |supplied| {
            let unchanged = Arc::ptr_eq(&checked, &supplied);
            async move {
                if !unchanged {
                    return Err(cordis_plugin_sdk::CallbackError::new(
                        "the pre-execution event received a different invocation",
                    ));
                }
                Ok(BeforeExecuteDecision::proceed())
            }
        })
        .await
        .map_err(run_error)?;
    let (proceed, reason) = decision.into_parts();
    if !proceed {
        return Err(Failure::Aborted(reason));
    }
    Ok(())
}

fn present(
    output: &Output,
    format: OutputFormat,
    result: Result<(String, CommandResult), Failure>,
) -> u8 {
    let (code, written) = match result {
        Ok((id, data)) => (0, output.write_result(format, &id, data)),
        Err(Failure::Arguments(error)) => (
            1,
            output.write_error(format, "cli.invalid_arguments", &error.0),
        ),
        Err(Failure::Aborted(message)) => (
            1,
            output.write_error(format, "cli.execution_aborted", &message),
        ),
        Err(Failure::Runtime(error)) => (
            2,
            output.write_error(format, "cli.execution_failed", &error.0),
        ),
    };
    if let Err(error) = written.and_then(|()| output.flush()) {
        let _diagnostic = output.diagnose_output_failure(&error);
        return 2;
    }
    code
}
