//! Handle platform login commands over the mounted identity plugin's private endpoint.

mod registration;
use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandIntent, CommandResult,
    OptionValue,
};
use cordis_plugin_sdk::Context;
use identity_and_credentials_contracts::platform_login::{
    LoginError, LoginTerminal, RemoteRevocation,
    local_command::{
        PlatformLoginCommand as Request, PlatformLoginCommandEndpoint,
        PlatformLoginCommandResult as Response, PlatformLoginOutcome, PlatformLoginPrompt,
    },
};
use registration::{
    AUTH_LOGIN, AUTH_LOGOUT, AUTH_STATUS, PLATFORM_LOGIN_LOGIN, PLATFORM_LOGIN_LOGOUT,
    PLATFORM_LOGIN_STATUS,
};
pub use registration::{PLATFORM_LOGIN_GROUP_ID, PlatformLoginCommandGroupPlugin};
use serde_json::json;
use std::{
    future::Future,
    io::{self, Write},
    path::PathBuf,
};
use tokio::sync::{mpsc, watch};

#[cfg(test)]
#[path = "../../tests/unit/plugin/tests/login_cli.rs"]
mod tests;

/// Usage for the product's top-level help.
pub const USAGE: &str =
    "codeagent-core auth <login|status|logout> [--data-dir <path>] [--profile <yaml>]";

/// Filesystem and provider requirements for one command invocation.
pub struct LoginMountOptions {
    /// Use the resident data directory when omitted.
    pub data_dir: Option<PathBuf>,
    /// An optional startup profile to apply within the data directory's persisted policy.
    pub profile: Option<PathBuf>,
    /// Status and logout can operate on local state with the provider offline.
    pub allow_offline: bool,
}

/// Supplies a scoped event endpoint and keeps its plugins alive for one command.
pub trait LoginCommandHost: Send + Sync + 'static {
    /// Endpoint bound by the identity plugin.
    type Endpoint: PlatformLoginCommandEndpoint;
    /// Owns the activated plugins and their instance lock.
    type Mount: LoginCommandMount;

    /// Read configuration and activate the endpoint for this invocation.
    fn open(
        &self,
        root: &Context,
        options: LoginMountOptions,
    ) -> impl Future<Output = io::Result<(Self::Endpoint, Self::Mount)>> + Send;
}

/// Releases an invocation's plugins and lock after the command has finished.
pub trait LoginCommandMount: Send {
    /// Wait for the plugins to shut down.
    fn close(self) -> impl Future<Output = io::Result<()>> + Send;
}

/// Implements the auth and platform-login command groups.
pub struct PlatformLoginCommands<H> {
    host: H,
    interrupted: watch::Receiver<bool>,
}

impl<H: LoginCommandHost> PlatformLoginCommands<H> {
    /// Use the host's per-invocation resources and process interruption signal.
    pub fn new(host: H, interrupted: watch::Receiver<bool>) -> Self {
        Self { host, interrupted }
    }

    async fn run(&self, root: &Context, invocation: Invocation) -> io::Result<CommandResult> {
        let Invocation {
            command,
            data_dir,
            profile,
        } = invocation;
        let options = LoginMountOptions {
            data_dir,
            profile,
            allow_offline: matches!(command, Command::Status | Command::Logout),
        };
        let (endpoint, mount) = self.host.open(root, options).await?;
        // Finish using the endpoint before shutdown waits for its clients to disconnect.
        let result = execute(command, endpoint, self.interrupted.clone()).await;
        let closed = mount.close().await;
        let result = result?;
        closed?;
        Ok(result)
    }
}

impl<H: LoginCommandHost> CommandGroupBackend for PlatformLoginCommands<H> {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        Invocation::new(intent).map(|_| ())
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let invocation = Invocation::new(intent).map_err(|error| CommandError(error.0))?;
            self.run(&caller.root(), invocation)
                .await
                .map_err(|error| CommandError(error.to_string()))
        })
    }
}

enum Command {
    Login,
    Status,
    Logout,
}

struct Invocation {
    command: Command,
    data_dir: Option<PathBuf>,
    profile: Option<PathBuf>,
}

impl Invocation {
    fn new(intent: &CommandIntent) -> Result<Self, ArgumentError> {
        let command = match intent.id.as_str() {
            AUTH_LOGIN | PLATFORM_LOGIN_LOGIN => Command::Login,
            AUTH_STATUS | PLATFORM_LOGIN_STATUS => Command::Status,
            AUTH_LOGOUT | PLATFORM_LOGIN_LOGOUT => Command::Logout,
            _ => return Err(ArgumentError("unknown platform login command".into())),
        };
        let path = |name| match intent.options.get(name) {
            Some(OptionValue::Text(value)) if !value.is_empty() => Some(PathBuf::from(value)),
            _ => None,
        };
        let data_dir = path("data-dir");
        let legacy = matches!(
            intent.id.as_str(),
            PLATFORM_LOGIN_LOGIN | PLATFORM_LOGIN_STATUS | PLATFORM_LOGIN_LOGOUT
        );
        if data_dir.is_none() && (legacy || intent.options.contains_key("data-dir")) {
            return Err(ArgumentError("--data-dir requires a path".into()));
        }
        let profile = path("profile");
        if profile.is_none() && intent.options.contains_key("profile") {
            return Err(ArgumentError("--profile requires a path".into()));
        }
        Ok(Self {
            command,
            data_dir,
            profile,
        })
    }
}

async fn execute(
    command: Command,
    login: impl PlatformLoginCommandEndpoint,
    interrupted: watch::Receiver<bool>,
) -> io::Result<CommandResult> {
    match command {
        Command::Login => render_login(&login, interrupted, write_pending).await,
        Command::Status => {
            let Response::Status(status) = login
                .request(Request::Status)
                .await
                .map_err(io::Error::other)?
            else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected platform login response",
                ));
            };
            let display = match &status.session {
                Some(session) => format!(
                    "Signed in as {}",
                    session.account.key.subject.escape_debug()
                ),
                None if status.provider_available => "No platform session".to_owned(),
                None => "No platform session. Login provider unavailable.".to_owned(),
            };
            Ok(CommandResult::new(
                json!({
                    "provider_available": status.provider_available,
                    "session": status.session,
                }),
                display,
            ))
        }
        Command::Logout => {
            let Response::Logout(result) = login
                .request(Request::Logout)
                .await
                .map_err(io::Error::other)?
            else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected platform login response",
                ));
            };
            let remote = match result.remote {
                RemoteRevocation::Revoked => "revoked",
                RemoteRevocation::Skipped => "skipped",
                RemoteRevocation::Unconfirmed => "unconfirmed",
            };
            Ok(CommandResult::new(
                json!({ "status": "logged_out", "had_session": result.had_session, "remote": remote }),
                "Signed out of the local platform session",
            ))
        }
    }
}

async fn render_login(
    login: &impl PlatformLoginCommandEndpoint,
    interrupted: watch::Receiver<bool>,
    render: impl FnOnce(&PlatformLoginPrompt) -> io::Result<()>,
) -> io::Result<CommandResult> {
    let (progress, mut prompts) = mpsc::channel(1);
    let request = login.request(Request::Login {
        progress,
        interrupted,
    });
    tokio::pin!(request);
    let mut render = Some(render);
    let mut display_prompt = |prompt: PlatformLoginPrompt| -> io::Result<()> {
        if let Some(render) = render.take() {
            render(&prompt)?;
            // A terminal response may already have ended the workflow.
            let _ = prompt.displayed.send(());
        }
        Ok(())
    };
    let response = loop {
        tokio::select! {
            biased;
            Some(prompt) = prompts.recv() => {
                if let Err(error) = display_prompt(prompt) {
                    prompts.close();
                    // The provider settles cancellation before the mount is released.
                    let _settled = request.await;
                    return Err(error);
                }
            }
            response = &mut request => {
                // The endpoint can queue its prompt and finish in the same poll.
                if let Ok(prompt) = prompts.try_recv() {
                    display_prompt(prompt)?;
                }
                break response;
            }
        }
    };
    let Response::Login(outcome) = response.map_err(io::Error::other)? else {
        return Err(io::Error::other(LoginError::InvalidInput));
    };
    match outcome {
        PlatformLoginOutcome::Authenticated(session) => {
            let display = format!(
                "Signed in as {}",
                session.account.key.subject.escape_debug()
            );
            Ok(CommandResult::new(
                json!({ "status": "authenticated", "session": session }),
                display,
            ))
        }
        PlatformLoginOutcome::Terminal(terminal) => {
            let (status, kind) = match terminal {
                LoginTerminal::Denied => ("denied", io::ErrorKind::PermissionDenied),
                LoginTerminal::Expired => ("expired", io::ErrorKind::TimedOut),
                LoginTerminal::Cancelled => ("cancelled", io::ErrorKind::Interrupted),
            };
            Err(io::Error::new(kind, format!("platform login {status}")))
        }
        PlatformLoginOutcome::UnknownAfterInterrupt => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "platform login outcome is unknown. Check auth status.",
        )),
    }
}

fn write_pending(prompt: &PlatformLoginPrompt) -> io::Result<()> {
    let mut output = io::stderr().lock();
    let data = json!({
        "status": "awaiting_user",
        "verification_url": prompt.verification_url,
        "user_code": prompt.user_code,
    });
    serde_json::to_writer(&mut output, &data).map_err(io::Error::other)?;
    writeln!(output)?;
    output.flush()
}
