//! Cordis adapter for CLI command orchestration.

use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    AppExit, AppReady, ArgumentError, AuthorizationDecision, AuthorizedInvocation, CmdlineArgs,
    CommandAuthorizeEvent, CommandDispatchEvent, CommandError, CommandNormalizeEvent,
    CommandRegistry, CommandResult, ReadyStatus,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext};

use crate::{InvocationParser, Output, OutputFormat, ParsedInvocation};

/// Output settings for the CLI plugin.
#[derive(Clone)]
pub struct CliConfig {
    output: Arc<Output>,
    default_format: OutputFormat,
}

impl CliConfig {
    /// Configure the CLI with its output writers and a text default.
    pub fn new(output: Output) -> Self {
        Self {
            output: Arc::new(output),
            default_format: OutputFormat::Text,
        }
    }

    /// Select the default output format for this application.
    pub fn with_default_format(mut self, default: OutputFormat) -> Self {
        self.default_format = default;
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
        let output = input.output.clone();
        let default = input.default_format;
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
            let parsed = args.call(|args, _| {
                InvocationParser::parse(args.as_slice(), &registry.list(), default)
            });
            let (format, outcome) = match parsed {
                Ok(Ok(parsed)) => (parsed.format, execute(context, registry, parsed).await),
                Ok(Err(error)) => (error.format, Err(Failure::Arguments(error.error))),
                Err(error) => (default, Err(run_error(error))),
            };
            let code = present(&output, format, outcome);
            if let Err(error) = exit.call(|exit, _| exit.request(code)) {
                let _diagnostic = output.diagnose_output_failure(&io::Error::other(error));
            }
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}

enum Failure {
    Arguments(ArgumentError),
    Denied(String),
    Runtime(CommandError),
}

fn run_error(error: impl std::fmt::Display) -> Failure {
    Failure::Runtime(CommandError(error.to_string()))
}

async fn execute(
    caller: Context,
    registry: Arc<CommandRegistry>,
    parsed: ParsedInvocation,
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

    let invocation = Arc::new(AuthorizedInvocation::new(normalized));
    let checked = invocation.clone();
    let decision = caller
        .waterfall::<CommandAuthorizeEvent, _, _>(invocation.clone(), move |supplied| {
            let unchanged = Arc::ptr_eq(&checked, &supplied);
            async move {
                if !unchanged {
                    return Err(cordis_plugin_sdk::CallbackError::new(
                        "authorization received a different invocation",
                    ));
                }
                Ok(AuthorizationDecision::Proceed)
            }
        })
        .await
        .map_err(run_error)?;
    if let AuthorizationDecision::Abort(message) = decision {
        return Err(Failure::Denied(message));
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
                        "the authorized invocation was replaced".into(),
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
        Err(Failure::Denied(message)) => (
            1,
            output.write_error(format, "cli.authorization_denied", &message),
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
