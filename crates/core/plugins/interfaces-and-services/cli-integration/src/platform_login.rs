//! Handle platform login commands over the mounted identity plugin's private endpoint.

use crate::{
    AUTH_LOGIN, AUTH_LOGOUT, AUTH_STATUS, PLATFORM_LOGIN_LOGIN, PLATFORM_LOGIN_LOGOUT,
    PLATFORM_LOGIN_STATUS,
};
use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandIntent, CommandResult,
    OptionValue,
};
use cordis_plugin_sdk::Context;
use identity_and_credentials_contracts::platform_login::{
    AttemptId, LoginError, LoginProgress, LoginTerminal, RemoteRevocation,
    local_command::{
        PlatformLoginCommand as Request, PlatformLoginCommandEndpoint,
        PlatformLoginCommandResult as Response,
    },
};
use serde_json::json;
use std::{
    future::Future,
    io::{self, Write},
    path::PathBuf,
    time::Duration,
};
use tokio::sync::watch;

#[cfg(test)]
#[path = "../tests/unit/platform_login.rs"]
mod tests;

/// Usage for the product's top-level help.
pub const USAGE: &str =
    "codeagent-core auth <login|status|logout> [--data-dir <path>] [--profile <yaml>]";

const PROVIDER_CANCEL_GRACE: Duration = Duration::from_millis(750);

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
        Command::Login => await_login(&login, interrupted).await,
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

async fn await_login(
    login: &impl PlatformLoginCommandEndpoint,
    mut interrupted: watch::Receiver<bool>,
) -> io::Result<CommandResult> {
    let mut progress = begin_with_interrupt(
        login_progress(login, Request::Begin),
        |attempt| login_progress(login, Request::Cancel(attempt)),
        &mut interrupted,
    )
    .await?;
    let mut shown = false;
    loop {
        match progress {
            LoginProgress::AwaitingUser {
                attempt_id,
                interaction,
            } => {
                if !shown {
                    let result = write_pending(
                        &interaction.verification_url,
                        interaction.user_code.as_deref(),
                    );
                    if let Err(error) = result {
                        let _ =
                            resolve_interrupted(login_progress(login, Request::Cancel(attempt_id)))
                                .await;
                        return Err(error);
                    }
                    shown = true;
                }
                let poll = async {
                    tokio::time::sleep(interaction.poll_interval.min(interaction.expires_in)).await;
                    login_progress(login, Request::Poll(attempt_id))
                        .await
                        .map_err(io::Error::other)
                };
                progress = tokio::select! {
                    biased;
                    _ = wait_for_interrupt(&mut interrupted) => {
                        resolve_interrupted(login_progress(login, Request::Cancel(attempt_id))).await?
                    }
                    result = poll => result?,
                };
            }
            LoginProgress::Authenticated(session) => {
                let display = format!(
                    "Signed in as {}",
                    session.account.key.subject.escape_debug()
                );
                return Ok(CommandResult::new(
                    json!({ "status": "authenticated", "session": session }),
                    display,
                ));
            }
            LoginProgress::Terminal(terminal) => {
                let (status, kind) = match terminal {
                    LoginTerminal::Denied => ("denied", io::ErrorKind::PermissionDenied),
                    LoginTerminal::Expired => ("expired", io::ErrorKind::TimedOut),
                    LoginTerminal::Cancelled => ("cancelled", io::ErrorKind::Interrupted),
                };
                return Err(io::Error::new(kind, format!("platform login {status}")));
            }
        }
    }
}

async fn login_progress(
    login: &impl PlatformLoginCommandEndpoint,
    request: Request,
) -> Result<LoginProgress, LoginError> {
    match login.request(request).await? {
        Response::Progress(progress) => Ok(progress),
        _ => Err(LoginError::InvalidInput),
    }
}

async fn wait_for_interrupt(interrupted: &mut watch::Receiver<bool>) {
    let _ = interrupted.wait_for(|value| *value).await;
}

async fn begin_with_interrupt<F>(
    begin: impl Future<Output = Result<LoginProgress, LoginError>>,
    cancel: impl FnOnce(AttemptId) -> F,
    interrupted: &mut watch::Receiver<bool>,
) -> io::Result<LoginProgress>
where
    F: Future<Output = Result<LoginProgress, LoginError>>,
{
    if *interrupted.borrow() {
        return Ok(LoginProgress::Terminal(LoginTerminal::Cancelled));
    }
    tokio::pin!(begin);
    let completed = tokio::select! {
        biased;
        result = &mut begin => Some(result),
        _ = wait_for_interrupt(interrupted) => None,
    };
    let completed = match completed {
        Some(result) if !*interrupted.borrow() => return result.map_err(io::Error::other),
        other => other,
    };
    // A successful begin may already be committing a credential on the
    // blocking worker. Keep its result during the existing signal grace.
    let settle = async {
        let progress = match completed {
            Some(result) => result?,
            None => begin.await?,
        };
        match progress {
            LoginProgress::AwaitingUser { attempt_id, .. } => cancel(attempt_id).await,
            known => Ok(known),
        }
    };
    tokio::time::timeout(PROVIDER_CANCEL_GRACE, settle)
        .await
        .map_err(|_| interrupted_outcome_unknown())?
        .map_err(io::Error::other)
}

async fn resolve_interrupted(
    cancellation: impl Future<Output = Result<LoginProgress, LoginError>>,
) -> io::Result<LoginProgress> {
    match tokio::time::timeout(PROVIDER_CANCEL_GRACE, cancellation).await {
        Ok(Ok(progress @ (LoginProgress::Authenticated(_) | LoginProgress::Terminal(_)))) => {
            Ok(progress)
        }
        _ => Err(interrupted_outcome_unknown()),
    }
}

fn interrupted_outcome_unknown() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "platform login outcome is unknown. Check auth status.",
    )
}

fn write_pending(url: &str, code: Option<&str>) -> io::Result<()> {
    let mut output = io::stderr().lock();
    let data = json!({ "status": "awaiting_user", "verification_url": url, "user_code": code });
    serde_json::to_writer(&mut output, &data).map_err(io::Error::other)?;
    writeln!(output)?;
    output.flush()
}
