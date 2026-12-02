//! Product command backend for offline platform login operations.

use crate::{
    TrustedCoreComposition,
    service::{lock_data_dir, platform_login::mount_platform_login},
};
use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandIntent, CommandResult,
    OptionValue,
};
use codeagent_plugin_cli_integration::{
    PLATFORM_LOGIN_LOGIN, PLATFORM_LOGIN_LOGOUT, PLATFORM_LOGIN_STATUS,
};
use cordis_rs::Context;
use core_contracts::{
    config::{PlatformLoginMode, Profile},
    platform_login::{
        LoginCaller, LoginError, LoginProgress, LoginScope, LoginTerminal, RemoteRevocation,
    },
};
use core_services::PlatformLoginService;
use serde_json::json;
use std::{
    future::Future,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/platform_login.rs"]
mod tests;

pub(super) const USAGE: &str =
    "codeagent-server platform-login <login|status|logout> --data-dir <path> [--profile <yaml>]";

const PROVIDER_CANCEL_GRACE: Duration = Duration::from_millis(750);

pub(super) struct PlatformLoginCommands {
    composition: TrustedCoreComposition,
    interrupted: watch::Receiver<bool>,
}

impl PlatformLoginCommands {
    pub(super) fn new(
        composition: TrustedCoreComposition,
        interrupted: watch::Receiver<bool>,
    ) -> Self {
        Self {
            composition,
            interrupted,
        }
    }
}

impl CommandGroupBackend for PlatformLoginCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        Invocation::new(intent).map(|_| ())
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let invocation = Invocation::new(intent).map_err(|error| CommandError(error.0))?;
            run(
                &caller.root(),
                invocation,
                self.composition.clone(),
                self.interrupted.clone(),
            )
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
    data_dir: PathBuf,
    profile: Option<PathBuf>,
}

impl Invocation {
    fn new(intent: &CommandIntent) -> Result<Self, ArgumentError> {
        let command = match intent.id.as_str() {
            PLATFORM_LOGIN_LOGIN => Command::Login,
            PLATFORM_LOGIN_STATUS => Command::Status,
            PLATFORM_LOGIN_LOGOUT => Command::Logout,
            _ => return Err(ArgumentError("unknown platform login command".into())),
        };
        let path = |name| match intent.options.get(name) {
            Some(OptionValue::Text(value)) if !value.is_empty() => Some(PathBuf::from(value)),
            _ => None,
        };
        let data_dir =
            path("data-dir").ok_or_else(|| ArgumentError("--data-dir requires a path".into()))?;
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

async fn run(
    root: &Context,
    invocation: Invocation,
    composition: TrustedCoreComposition,
    interrupted: watch::Receiver<bool>,
) -> io::Result<CommandResult> {
    let Invocation {
        command,
        data_dir,
        profile,
    } = invocation;
    let (profile, data_dir, lock) = tokio::task::spawn_blocking(move || {
        let data_dir = std::path::absolute(data_dir)?;
        let lock = lock_data_dir(&data_dir).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "platform login data directory is already in use",
                )
            } else {
                error
            }
        })?;
        let profile = match profile {
            Some(path) => {
                Profile::from_yaml("platform login profile", &std::fs::read_to_string(path)?)
                    .map_err(io::Error::other)?
            }
            None => Profile::default(),
        };
        Ok::<_, io::Error>((profile, data_dir, Arc::new(lock)))
    })
    .await
    .map_err(io::Error::other)??;
    let mut policy = profile.security.platform_login;
    // Local status and logout remain available if the selected backend is offline.
    if !matches!(command, Command::Login) {
        policy.mode = PlatformLoginMode::Optional;
    }
    let mount = mount_platform_login(
        root,
        &data_dir,
        lock,
        &policy,
        Duration::from_secs(profile.runtime.health_probe_deadline_seconds),
        composition,
    )
    .await?;
    let result = execute(command, &mount.service(), interrupted).await;
    let closed = mount.close().await;
    match (result, closed) {
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        (Ok(result), Ok(())) => Ok(result),
    }
}

async fn execute(
    command: Command,
    login: &PlatformLoginService,
    interrupted: watch::Receiver<bool>,
) -> io::Result<CommandResult> {
    let scope = LoginScope::global();
    match command {
        Command::Login => await_login(login, &scope, interrupted).await,
        Command::Status => {
            let status = login.status(&scope).await.map_err(io::Error::other)?;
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
            let result = login.logout(&scope).await.map_err(io::Error::other)?;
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
    login: &PlatformLoginService,
    scope: &LoginScope,
    mut interrupted: watch::Receiver<bool>,
) -> io::Result<CommandResult> {
    let caller = LoginCaller::new("local-cli").map_err(io::Error::other)?;
    let mut progress = tokio::select! {
        biased;
        _ = wait_for_interrupt(&mut interrupted) => LoginProgress::Terminal(LoginTerminal::Cancelled),
        result = login.begin(&caller, scope) => result.map_err(io::Error::other)?,
    };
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
                        let _ = login.cancel(&caller, scope, &attempt_id).await;
                        return Err(error);
                    }
                    shown = true;
                }
                let poll = async {
                    tokio::time::sleep(interaction.poll_interval.min(interaction.expires_in)).await;
                    login
                        .poll(&caller, scope, &attempt_id)
                        .await
                        .map_err(io::Error::other)
                };
                progress = tokio::select! {
                    biased;
                    _ = wait_for_interrupt(&mut interrupted) => {
                        resolve_interrupted(login.cancel(&caller, scope, &attempt_id)).await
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

async fn wait_for_interrupt(interrupted: &mut watch::Receiver<bool>) {
    let _ = interrupted.wait_for(|value| *value).await;
}

async fn resolve_interrupted(
    cancellation: impl Future<Output = Result<LoginProgress, LoginError>>,
) -> LoginProgress {
    match tokio::time::timeout(PROVIDER_CANCEL_GRACE, cancellation).await {
        Ok(Ok(progress @ (LoginProgress::Authenticated(_) | LoginProgress::Terminal(_)))) => {
            progress
        }
        _ => LoginProgress::Terminal(LoginTerminal::Cancelled),
    }
}

fn write_pending(url: &str, code: Option<&str>) -> io::Result<()> {
    let mut output = io::stderr().lock();
    let data = json!({ "status": "awaiting_user", "verification_url": url, "user_code": code });
    serde_json::to_writer(&mut output, &data).map_err(io::Error::other)?;
    writeln!(output)?;
    output.flush()
}
