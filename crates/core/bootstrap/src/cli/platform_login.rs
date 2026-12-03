//! Product command backend for offline platform login operations.

use crate::{
    platform_login::PlatformLoginExtension,
    service::{
        lock_data_dir,
        platform_login::{mount_platform_login, resolve_platform_login_policy},
    },
};
use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandIntent, CommandResult,
    OptionValue,
};
use codeagent_plugin_cli_integration::{
    AUTH_LOGIN, AUTH_LOGOUT, AUTH_STATUS, PLATFORM_LOGIN_LOGIN, PLATFORM_LOGIN_LOGOUT,
    PLATFORM_LOGIN_STATUS,
};
use codeagent_plugin_identity_and_credentials::{
    PlatformLoginCommand as Request, PlatformLoginCommandBinding, PlatformLoginCommandClient,
    PlatformLoginCommandResult as Response,
};
use configuration_and_feature_flags_contracts::config::PlatformLoginMode;
use cordis_rs::Context;
use identity_and_credentials_contracts::platform_login::{
    AttemptId, LoginError, LoginProgress, LoginTerminal, RemoteRevocation,
};
use serde_json::json;
use std::{
    fs::OpenOptions,
    future::Future,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/platform_login.rs"]
mod tests;

pub(super) const USAGE: &str =
    "codeagent auth <login|status|logout> [--data-dir <path>] [--profile <yaml>]";

const PROVIDER_CANCEL_GRACE: Duration = Duration::from_millis(750);

pub(super) struct PlatformLoginCommands {
    extension: PlatformLoginExtension,
    interrupted: watch::Receiver<bool>,
}

impl PlatformLoginCommands {
    pub(super) fn new(
        extension: PlatformLoginExtension,
        interrupted: watch::Receiver<bool>,
    ) -> Self {
        Self {
            extension,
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
                self.extension.clone(),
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

async fn run(
    root: &Context,
    invocation: Invocation,
    extension: PlatformLoginExtension,
    interrupted: watch::Receiver<bool>,
) -> io::Result<CommandResult> {
    let Invocation {
        command,
        data_dir,
        profile,
    } = invocation;
    let explicit_yaml = match profile {
        Some(path) => Some(
            tokio::task::spawn_blocking(move || read_explicit_profile(&path))
                .await
                .map_err(io::Error::other)??,
        ),
        None => None,
    };
    let (mut policy, probe_timeout, data_dir, lock) = tokio::task::spawn_blocking(move || {
        let data_dir = match data_dir {
            Some(data_dir) => std::path::absolute(data_dir)?,
            None => super::resident_data_dir::default_data_dir()?,
        };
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
        let (policy, probe_timeout) =
            resolve_platform_login_policy(&data_dir, explicit_yaml.as_deref())?;
        Ok::<_, io::Error>((policy, probe_timeout, data_dir, Arc::new(lock)))
    })
    .await
    .map_err(io::Error::other)??;
    // Local status and logout remain available if the selected backend is offline.
    if !matches!(command, Command::Login) {
        policy.mode = PlatformLoginMode::Optional;
    }
    let commands = PlatformLoginCommandBinding::default();
    let mount = mount_platform_login(
        root,
        &data_dir,
        lock,
        &policy,
        probe_timeout,
        extension,
        Some(commands.clone()),
    )
    .await?;
    let result = match commands.client(root) {
        Ok(client) => execute(command, &client, interrupted).await,
        Err(error) => Err(io::Error::other(error)),
    };
    let closed = mount.close().await;
    match (result, closed) {
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        (Ok(result), Ok(())) => Ok(result),
    }
}

fn read_explicit_profile(path: &Path) -> io::Result<String> {
    let invalid_type = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "profile must be a regular file",
        )
    };
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        // Follow symlinks to ordinary files without waiting on a FIFO writer.
        options.custom_flags((OFlags::NONBLOCK | OFlags::NOCTTY).bits() as i32);
    }
    let mut file = options.open(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType};
        // SAFETY: The opened File keeps this handle valid during the call.
        if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
            return Err(invalid_type());
        }
    }
    if !file.metadata()?.is_file() {
        return Err(invalid_type());
    }
    let mut yaml = String::new();
    file.read_to_string(&mut yaml)?;
    Ok(yaml)
}

async fn execute(
    command: Command,
    login: &PlatformLoginCommandClient,
    interrupted: watch::Receiver<bool>,
) -> io::Result<CommandResult> {
    match command {
        Command::Login => await_login(login, interrupted).await,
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
    login: &PlatformLoginCommandClient,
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
    login: &PlatformLoginCommandClient,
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
