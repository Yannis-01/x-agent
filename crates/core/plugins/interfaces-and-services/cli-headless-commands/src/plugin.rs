//! Cordis adapters: the host slot for headless runs and the command that prints a reply.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec, OptionSpec, OptionValue,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::json;

use crate::{ExecutionMode, HeadlessBackend, HeadlessRequest, HeadlessService, PermissionMode};

mod factory;
mod shared_host;
pub use factory::{Activation, Factory};
pub use shared_host::SharedHeadlessPlugin;

const PRINT: &str = "headless.print";
const PROMPT: &str = "prompt";
const MODEL: &str = "model";
const AGENT: &str = "agent";
const PERMISSION_MODE: &str = "permission-mode";
const SYSTEM_PROMPT: &str = "system-prompt";
const SYSTEM_PROMPT_FILE: &str = "system-prompt-file";
const ALLOWED_TOOLS: &str = "allowed-tools";
const TOOLS: &str = "tools";
const DISALLOWED_TOOLS: &str = "disallowed-tools";
const REPLAY: &str = "replay-user-messages";
const ADD_DIR: &str = "add-dir";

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

/// Registers -p/--print with the options of one prompt request.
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
        let mut command = CommandSpec::flag(
            PRINT,
            &["--print", "-p"],
            "Send one prompt, print the reply and exit",
        )
        .with_positional(PROMPT, "The prompt to send", true);
        command.options = vec![
            value(
                "model-address",
                "Standalone loopback model socket (requires --model codeagent.provider.loopback-text/NAME)",
            ),
            value(
                "worktree",
                "Create a named Git worktree for this run (-w NAME)",
            ),
            value(
                "execution-mode",
                "Execution ownership: standalone (default) or shared",
            ),
            value(
                "sdk-url",
                "Explicit shared service URL; never fall back to another service",
            ),
            value(
                MODEL,
                "Model written as <provider>/<model>; the default model is used when omitted",
            ),
            value(AGENT, "Agent name used for the session and run"),
            value(
                PERMISSION_MODE,
                "Session permission mode: default, plan, acceptEdits, bypassPermissions, dontAsk or auto",
            ),
            value(
                SYSTEM_PROMPT,
                "Text that replaces the default system prompt",
            ),
            value(
                SYSTEM_PROMPT_FILE,
                "File whose text replaces the default system prompt",
            ),
            value(
                ALLOWED_TOOLS,
                "Comma-separated tools that stay available; --tools is the same option",
            ),
            value(TOOLS, "Other spelling of --allowed-tools"),
            value(
                DISALLOWED_TOOLS,
                "Comma-separated tools that are never available",
            ),
            flag(REPLAY, "Print the prompt before the reply"),
            value(
                ADD_DIR,
                "Comma-separated absolute directories the session may read and write in addition to its working directory",
            ),
        ];
        let commands = vec![command];
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, commands, realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}
fn value(name: &str, description: &str) -> OptionSpec {
    OptionSpec {
        name: name.into(),
        description: description.into(),
        takes_value: true,
    }
}

fn flag(name: &str, description: &str) -> OptionSpec {
    OptionSpec {
        name: name.into(),
        description: description.into(),
        takes_value: false,
    }
}

/// Sends the prompt to the host and presents the reply.
struct PrintCommand;

impl CommandGroupBackend for PrintCommand {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        if intent.id != PRINT {
            return Err(ArgumentError("unknown headless command".into()));
        }
        request(intent).map(|_| ())
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let request = request(intent).map_err(|error| CommandError(error.0))?;
            let replay = request.replay_user_messages.then(|| request.prompt.clone());
            let outcome = caller
                .lease_visible::<HeadlessService>()
                .map_err(|_| unavailable())?
                .call_async(|service| service.run(request))
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            let mut display = replay
                .map(|prompt| format!("{prompt}\n\n"))
                .unwrap_or_default();
            match (outcome.reply, outcome.failure) {
                (Some(reply), _) if !reply.trim().is_empty() => {
                    display.push_str(&reply);
                    Ok(CommandResult::new(json!({ "reply": reply }), display))
                }
                (_, Some(reason)) => Err(CommandError(reason)),
                _ => Err(CommandError("the run finished without a reply".into())),
            }
        })
    }
}

fn text<'a>(intent: &'a CommandIntent, name: &str) -> Result<Option<&'a str>, ArgumentError> {
    match intent.options.get(name) {
        None => Ok(None),
        Some(OptionValue::Text(value)) => Ok(Some(value.as_str())),
        Some(OptionValue::Present) => Err(ArgumentError(format!("--{name} requires a value"))),
    }
}

fn names(value: Option<&str>) -> Option<Vec<String>> {
    value.map(|list| {
        list.split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

fn request(intent: &CommandIntent) -> Result<HeadlessRequest, ArgumentError> {
    let sdk_url = text(intent, "sdk-url")?.map(str::to_owned);
    let execution_mode = match text(intent, "execution-mode")? {
        None if sdk_url.is_some() => ExecutionMode::Shared,
        None | Some("standalone") if sdk_url.is_none() => ExecutionMode::Standalone,
        Some("shared") => ExecutionMode::Shared,
        _ => return Err(ArgumentError(
            "--execution-mode must be standalone or shared; standalone conflicts with --sdk-url"
                .into(),
        )),
    };
    let prompt = intent
        .positionals
        .get(PROMPT)
        .map(String::as_str)
        .filter(|prompt| !prompt.trim().is_empty())
        .ok_or_else(|| ArgumentError("a prompt is required after --print".into()))?;
    let model = match text(intent, MODEL)? {
        None => None,
        Some(value) => {
            let (provider, model) = value
                .split_once('/')
                .filter(|(provider, model)| !provider.trim().is_empty() && !model.trim().is_empty())
                .ok_or_else(|| {
                    ArgumentError("--model must be written as <provider>/<model>".into())
                })?;
            Some((provider.trim().to_owned(), model.trim().to_owned()))
        }
    };
    let agent = match text(intent, AGENT)? {
        Some(value) if value.trim().is_empty() => {
            return Err(ArgumentError("--agent requires a non-empty name".into()));
        }
        Some(value) => Some(value.trim().to_owned()),
        None => None,
    };
    let permission_mode = text(intent, PERMISSION_MODE)?
        .map(parse_permission_mode)
        .transpose()?;
    let from_text = text(intent, SYSTEM_PROMPT)?;
    let from_file = text(intent, SYSTEM_PROMPT_FILE)?;
    if from_text.is_some() && from_file.is_some() {
        return Err(ArgumentError(
            "--system-prompt and --system-prompt-file cannot be combined".into(),
        ));
    }
    let system_prompt = match (from_text, from_file) {
        (Some(text), None) => Some(text.to_owned()),
        (None, Some(path)) => {
            let path = std::path::PathBuf::from(path);
            Some(std::fs::read_to_string(&path).map_err(|error| {
                ArgumentError(format!("cannot read {}: {error}", path.display()))
            })?)
        }
        _ => None,
    };
    let listed = match (text(intent, ALLOWED_TOOLS)?, text(intent, TOOLS)?) {
        (Some(_), Some(_)) => {
            return Err(ArgumentError(
                "--tools and --allowed-tools cannot be combined".into(),
            ));
        }
        (allowed, tools) => allowed.or(tools),
    };
    let model_address = text(intent, "model-address")?.map(|raw| {
        let address = raw.parse::<std::net::SocketAddr>().ok()
            .filter(|a| a.ip().is_loopback() && a.port() != 0);
        let valid = execution_mode == ExecutionMode::Standalone &&
            model.as_ref().is_some_and(|(provider, _)| provider == "codeagent.provider.loopback-text");
        address.filter(|_| valid).ok_or_else(|| ArgumentError(
            "--model-address requires standalone, a loopback socket and --model codeagent.provider.loopback-text/NAME".into()))
    }).transpose()?;
    Ok(HeadlessRequest {
        model_address,
        execution_mode,
        sdk_url,
        worktree: text(intent, "worktree")?.map(str::to_owned),
        cwd: Some(
            std::env::current_dir()
                .map_err(|_| ArgumentError("current directory is unavailable".into()))?,
        ),
        prompt: prompt.to_owned(),
        model,
        agent,
        permission_mode,
        system_prompt,
        allowed_tools: names(listed),
        disallowed_tools: names(text(intent, DISALLOWED_TOOLS)?).unwrap_or_default(),
        additional_directories: names(text(intent, ADD_DIR)?)
            .unwrap_or_default()
            .into_iter()
            .map(std::path::PathBuf::from)
            .collect(),
        replay_user_messages: matches!(intent.options.get(REPLAY), Some(OptionValue::Present)),
    })
}

fn parse_permission_mode(value: &str) -> Result<PermissionMode, ArgumentError> {
    let normalized = value.trim().to_ascii_lowercase().replace(['-', '_'], "");
    match normalized.as_str() {
        "acceptedits" => Ok(PermissionMode::AcceptEdits),
        "bypasspermissions" => Ok(PermissionMode::BypassPermissions),
        "default" => Ok(PermissionMode::Default),
        "dontask" => Ok(PermissionMode::DontAsk),
        "plan" => Ok(PermissionMode::Plan),
        "auto" => Ok(PermissionMode::Auto),
        _ => Err(ArgumentError(
            "--permission-mode must be default, plan, acceptEdits, bypassPermissions, dontAsk or auto"
                .into(),
        )),
    }
}

fn unavailable() -> CommandError {
    CommandError("prompts cannot run because the agent runtime is not loaded".into())
}
