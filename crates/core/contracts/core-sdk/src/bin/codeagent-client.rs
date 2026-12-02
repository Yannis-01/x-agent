//! 最小本机终端消费端，仅通过公开协议访问服务。

#[path = "codeagent_client/approval.rs"]
mod approval;
#[path = "codeagent_client/backup.rs"]
mod backup;
#[path = "codeagent_client/branches.rs"]
mod branches;
#[path = "codeagent_client/browser.rs"]
mod browser;
#[path = "codeagent_client/credentials.rs"]
mod credentials;
#[path = "codeagent_client/diagnostics.rs"]
mod diagnostics;
#[path = "codeagent_client/export_destination.rs"]
mod export_destination;
#[path = "codeagent_client/health.rs"]
mod health;
#[path = "codeagent_client/maintenance.rs"]
mod maintenance;
#[path = "codeagent_client/model_credential.rs"]
mod model_credential;
#[path = "codeagent_client/notifications.rs"]
mod notifications;
#[path = "codeagent_client/plugins.rs"]
mod plugins;
#[path = "codeagent_client/profile.rs"]
mod profile;
#[path = "codeagent_client/session_export.rs"]
mod session_export;
#[path = "codeagent_client/update.rs"]
mod update;

use core_contracts::{
    CancelTurn, CreateSession, DEFAULT_EVENT_PAGE_SIZE, Durability, ResumeTurn, SessionId,
    SubmitTurn,
};
use core_sdk::{
    BackupCommand, Client, ClientError, CreateBranch, Event, MaintenanceClient, SessionBranch,
    SessionLifecycleCommand, SubscriptionTransport,
    feature_flags::{ClientFeatureFlags, ClientType},
};
use serde::Serialize;
use std::{
    env,
    error::Error,
    io::{self, BufRead, Read},
    net::SocketAddr,
    path::PathBuf,
    process::ExitCode,
};

type CliResult<T> = Result<T, Box<dyn Error>>;

const PRODUCT_VERSION: &str = match option_env!("CODEAGENT3_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

const HELP: &str = "codeagent-client [--disable-update] <command>
codeagent-client --version
codeagent-client server status
codeagent-client server health-check
codeagent-client recovery status
codeagent-client recovery report
codeagent-client maintenance status
codeagent-client maintenance enter <request-id> <key>
codeagent-client maintenance exit <request-id> <key>
codeagent-client diagnostics export --output <zip-path>
codeagent-client notification list [--after <id>]
codeagent-client notification acknowledge <notification-id> <event-id> <request-id> <key> <resource-version>
codeagent-client browser code
codeagent-client credential logout
codeagent-client credential revoke-device <device-id> --confirm
codeagent-client update [check|access|prepare|-f|--force]
codeagent-client upgrade [check|access|prepare|-f|--force]
codeagent-client install <download-path>
codeagent-client profile status
codeagent-client profile update <yaml-file> <request-id> <key>
codeagent-client profile rollback <request-id> <key>
codeagent-client model-credential status
codeagent-client model-credential rotate <request-id> <key> --stdin
codeagent-client plugin list
codeagent-client plugin status <plugin-id>
codeagent-client plugin health <plugin-id>
codeagent-client plugin upgrade <plugin-id> <request-id> <key> <installed-version> <zip-sha256>
codeagent-client plugin rollback <plugin-id> <request-id> <key>
codeagent-client plugin disable <plugin-id> <request-id> <key>
codeagent-client plugin emergency-revoke <plugin-id> <version> <zip-sha256> --reason <reason> --confirm
codeagent-client backup create <request-id> <key>
codeagent-client approval respond <approval-id> <request-id> <key> <version> <approved|denied|cancelled>
codeagent-client approval renew <approval-id> <request-id> <key> <suspended-version>
codeagent-client approval candidates [after-turn-id]
codeagent-client session create <request-id> <key> <workspace> <title> <profile>
codeagent-client session list [--after <id>]
codeagent-client session branch create <session-id> <branch-id> [--parent <branch-id>] [--fork <event-id>]
codeagent-client session snapshot <session-id>
codeagent-client session backup <session-id>
codeagent-client session export <session-id> --output <zip-path>
codeagent-client session archive <session-id> <request-id> <key> <version>
codeagent-client session restore <session-id> <request-id> <key> <version>
codeagent-client session message <session-id> <message-id>
codeagent-client session events <session-id>
codeagent-client session watch <session-id> <sse|ws>
codeagent-client turn submit <session-id> <request-id> <key> <input> [--branch <branch-id>]
codeagent-client turn cancel <turn-id> <request-id> <key> <version> <reason>
codeagent-client turn resume <turn-id> <request-id> <key> <version>

CODEAGENT_ADDRESS defaults to 127.0.0.1:8765.
--disable-update skips ordinary update checks before commands. Forced notices remain enabled.
The ordinary client uses CODEAGENT_BEARER_TOKEN or the system credential store.
Managed maintenance status and notifications can use a dedicated system credential.
Manual maintenance commands require an explicit trusted launcher CODEAGENT_BEARER_TOKEN.
Plugin health runs the service-wide check and filters the returned report locally.
Approval commands use the distinct system approval credential.
Plugin management uses the distinct system plugin credential or a trusted launcher token.
Emergency revocation uses a trusted launcher CODEAGENT_BEARER_TOKEN or the dedicated managed emergency credential.";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match run(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", error.to_string().escape_debug());
            ExitCode::FAILURE
        }
    }
}

async fn run(args: &[&str]) -> CliResult<()> {
    let (args, force_only) = match args {
        ["--disable-update", rest @ ..] => (rest, true),
        _ => (args, false),
    };
    match args {
        [] | ["--help" | "-h" | "help"] => {
            println!("{HELP}");
            return Ok(());
        }
        ["--version" | "-v" | "-V"] => {
            println!("codeagent-client {PRODUCT_VERSION}");
            return Ok(());
        }
        _ => {}
    }
    let address: SocketAddr = env::var("CODEAGENT_ADDRESS")
        .unwrap_or_else(|_| "127.0.0.1:8765".to_owned())
        .parse()?;
    if let ["update" | "upgrade" | "--update" | "--upgrade", rest @ ..] = args {
        return update::run(address, rest).await;
    }
    if let ["install", rest @ ..] = args {
        return update::install(address, rest).await;
    }
    let preflight = update::Preflight::Command { force_only };
    if let ["approval", rest @ ..] = args {
        return preflight
            .with_launcher(address, approval::run(address, rest))
            .await;
    }
    if let ["browser", rest @ ..] = args {
        return update::Preflight::Authentication { force_only }
            .with_launcher(address, browser::run(address, rest))
            .await;
    }
    if let ["credential", rest @ ..] = args {
        return credentials::run(address, rest, force_only).await;
    }
    if let ["maintenance", rest @ ..] = args {
        if let ["exit", ..] = rest {
            return maintenance::run(address, rest).await;
        }
        return preflight
            .with_launcher(address, maintenance::run(address, rest))
            .await;
    }
    if let ["profile", rest @ ..] = args {
        return preflight
            .with_launcher(address, profile::run(address, rest))
            .await;
    }
    if let ["model-credential", rest @ ..] = args {
        return preflight
            .with_launcher(address, model_credential::run(address, rest))
            .await;
    }
    if let ["plugin", "emergency-revoke", ..] = args {
        // 紧急撤销属于恢复操作，不得被版本准入或查新结果拦截。
        return plugins::run(address, &args[1..]).await;
    }
    if let ["plugin", rest @ ..] = args
        && rest != ["list"]
        && rest.first() != Some(&"health")
    {
        return preflight
            .with_launcher(address, plugins::run(address, rest))
            .await;
    }
    let command = CliCommand::parse(args)?;
    let allow_maintenance = env::var_os("CODEAGENT_BEARER_TOKEN").is_none();
    let connection = ordinary_client(address).await;
    // 托管恢复模式没有可信设备表。只为状态和通知命令读取专用系统凭据。
    let unauthorized = connection.as_ref().err().is_some_and(|error| {
        error
            .downcast_ref::<ClientError>()
            .is_some_and(authentication_missing)
            || matches!(
                error.downcast_ref::<agent_local_credentials::CredentialError>(),
                Some(agent_local_credentials::CredentialError::InvalidCredential)
            )
    });
    if unauthorized
        && allow_maintenance
        && matches!(
            &command,
            CliCommand::ServerStatus | CliCommand::Notification(_)
        )
        && let Some(client) = maintenance_client(address)?
    {
        return match command {
            CliCommand::ServerStatus => print_json(&client.service_status().await?),
            CliCommand::Notification(action) => action.execute_maintenance(&client).await,
            _ => {
                unreachable!("maintenance credential used only by status and notification commands")
            }
        };
    }
    let client = connection?;
    if !preflight.permits(&client).await {
        return Ok(());
    }
    let flags = ClientFeatureFlags::start(ClientType::SdkCli, PRODUCT_VERSION);
    let result = execute(command, &client, allow_maintenance, &flags, address).await;
    flags.shutdown().await;
    client.close();
    result
}

async fn execute(
    command: CliCommand,
    client: &Client,
    allow_maintenance: bool,
    flags: &ClientFeatureFlags,
    address: SocketAddr,
) -> CliResult<()> {
    match command {
        CliCommand::ServerStatus => print_json(&client.service_status().await?)?,
        CliCommand::HealthCheck(check) => check.execute(client).await?,
        CliCommand::RecoveryStatus => print_json(&client.recovery_status().await?)?,
        CliCommand::RecoveryReport => print_json(&client.recovery_report().await?)?,
        CliCommand::ExportDiagnostics(path) => diagnostics::save(client, &path).await?,
        CliCommand::Notification(action) => {
            action
                .execute(client, allow_maintenance, || maintenance_client(address))
                .await?
        }
        CliCommand::ListPlugins => print_json(&client.list_plugins().await?)?,
        CliCommand::CreateBackup(input) => backup::create(client, &input).await?,
        CliCommand::Create(input) => print_json(&client.create_session(&input).await?)?,
        CliCommand::ListSessions(after) => {
            print_json(&client.list_sessions(after.as_deref(), 50).await?)?
        }
        CliCommand::CreateBranch(session, input) => {
            print_json(&client.create_branch(&session, &input).await?)?
        }
        CliCommand::Snapshot(session) => print_json(&client.get_snapshot(&session).await?)?,
        CliCommand::Backup(session) => print_json(&client.session_backup_status(&session).await?)?,
        CliCommand::Export(session, path) => session_export::save(client, &session, &path).await?,
        CliCommand::Archive(session, input) => {
            print_json(&client.archive_session(&session, &input).await?)?
        }
        CliCommand::Restore(session, input) => {
            print_json(&client.restore_session(&session, &input).await?)?
        }
        CliCommand::Message(session, message) => {
            print_json(&client.get_message(&session, &message).await?)?
        }
        CliCommand::Events(session) => print_history(client, &session).await?,
        CliCommand::Watch(session, mode) => {
            flags.set_session(&session);
            let mut resumed = client.resume_events(&session, mode, None).await?;
            print_json(&resumed.snapshot)?;
            while let Some(event) = resumed.subscription.next_event().await? {
                print_event(&event)?;
            }
        }
        CliCommand::Submit(input, branch) => {
            flags.set_session(&input.session_id);
            let receipt = match branch {
                Some(branch) => client.submit_turn_in_branch(&input, &branch).await?,
                None => client.submit_turn(&input).await?,
            };
            print_json(&receipt)?;
        }
        CliCommand::Cancel(input) => print_json(&client.cancel_turn(&input).await?)?,
        CliCommand::Resume(input) => print_json(&client.resume_turn(&input).await?)?,
    }
    Ok(())
}

async fn ordinary_client(address: SocketAddr) -> CliResult<Client> {
    let token = agent_local_credentials::client_token(address)?;
    Ok(Client::connect(address, token.as_ref().map(|token| token.as_str())).await?)
}

fn maintenance_client(address: SocketAddr) -> CliResult<Option<MaintenanceClient>> {
    let credential = agent_local_credentials::maintenance_token(address)?;
    Ok(credential
        .as_ref()
        .map(|token| MaintenanceClient::connect(address, token.as_str()))
        .transpose()?)
}

fn authentication_missing(error: &ClientError) -> bool {
    matches!(error, ClientError::Api(problem) if problem.status == 401)
        || matches!(error, ClientError::HttpStatus(401))
}

enum CliCommand {
    ServerStatus,
    HealthCheck(health::HealthCheck),
    RecoveryStatus,
    RecoveryReport,
    ExportDiagnostics(PathBuf),
    Notification(notifications::Command),
    ListPlugins,
    CreateBackup(BackupCommand),
    Create(CreateSession),
    ListSessions(Option<String>),
    CreateBranch(SessionId, CreateBranch),
    Snapshot(SessionId),
    Backup(SessionId),
    Export(SessionId, PathBuf),
    Archive(SessionId, SessionLifecycleCommand),
    Restore(SessionId, SessionLifecycleCommand),
    Message(SessionId, String),
    Events(SessionId),
    Watch(SessionId, SubscriptionTransport),
    Submit(SubmitTurn, Option<SessionBranch>),
    Cancel(CancelTurn),
    Resume(ResumeTurn),
}

impl CliCommand {
    fn parse(args: &[&str]) -> CliResult<Self> {
        let command = match args {
            ["server", "status"] => Self::ServerStatus,
            ["server", "health-check"] => Self::HealthCheck(health::HealthCheck::Service),
            ["recovery", "status"] => Self::RecoveryStatus,
            ["recovery", "report"] => Self::RecoveryReport,
            ["diagnostics", "export", "--output", path] => {
                Self::ExportDiagnostics(PathBuf::from(path))
            }
            ["notification", rest @ ..] => Self::Notification(notifications::Command::parse(rest)?),
            ["plugin", "list"] => Self::ListPlugins,
            ["plugin", "health", id] => Self::HealthCheck(health::HealthCheck::plugin(id)?),
            ["backup", "create", request, key] => Self::CreateBackup(BackupCommand {
                request_id: (*request).into(),
                idempotency_key: (*key).into(),
            }),
            ["session", "create", request, key, workspace, title, profile] => {
                Self::Create(CreateSession {
                    request_id: (*request).into(),
                    idempotency_key: (*key).into(),
                    workspace_id: (*workspace).into(),
                    title: (*title).into(),
                    config_profile: (*profile).into(),
                })
            }
            ["session", "list"] => Self::ListSessions(None),
            ["session", "list", "--after", id] => Self::ListSessions(Some((*id).to_owned())),
            ["session", "branch", "create", session, branch, options @ ..] => {
                Self::CreateBranch((*session).into(), branches::create_branch(branch, options)?)
            }
            ["session", "snapshot", session] => Self::Snapshot((*session).into()),
            ["session", "backup", session] => Self::Backup((*session).into()),
            ["session", "export", session, "--output", path] => {
                Self::Export((*session).into(), PathBuf::from(path))
            }
            [
                "session",
                action @ ("archive" | "restore"),
                session,
                request,
                key,
                version,
            ] => {
                let input = SessionLifecycleCommand {
                    request_id: (*request).into(),
                    idempotency_key: (*key).into(),
                    state_version: version.parse()?,
                };
                if *action == "archive" {
                    Self::Archive((*session).into(), input)
                } else {
                    Self::Restore((*session).into(), input)
                }
            }
            ["session", "message", session, message] => {
                Self::Message((*session).into(), (*message).into())
            }
            ["session", "events", session] => Self::Events((*session).into()),
            ["session", "watch", session, "sse"] => {
                Self::Watch((*session).into(), SubscriptionTransport::Sse)
            }
            ["session", "watch", session, "ws"] => {
                Self::Watch((*session).into(), SubscriptionTransport::WebSocket)
            }
            ["turn", "submit", session, request, key, input, options @ ..] => Self::Submit(
                SubmitTurn::new(
                    (*request).into(),
                    (*key).into(),
                    (*session).into(),
                    (*input).into(),
                ),
                branches::select_branch(session, options)?,
            ),
            ["turn", "cancel", id, request, key, version, reason] => Self::Cancel(CancelTurn {
                request_id: (*request).into(),
                idempotency_key: (*key).into(),
                turn_id: (*id).into(),
                state_version: version.parse()?,
                reason: (*reason).into(),
            }),
            ["turn", "resume", id, request, key, version] => Self::Resume(ResumeTurn {
                request_id: (*request).into(),
                idempotency_key: (*key).into(),
                turn_id: (*id).into(),
                state_version: version.parse()?,
            }),
            _ => return Err("Invalid command. Use --help to list supported commands.".into()),
        };
        Ok(command)
    }
}

async fn print_history(client: &Client, session: &SessionId) -> CliResult<()> {
    let mut cursor = None;
    loop {
        let page = client
            .read_events(session, cursor.as_ref(), DEFAULT_EVENT_PAGE_SIZE)
            .await?;
        for event in &page.events {
            print_event(event)?;
        }
        if !page.has_more {
            return Ok(());
        }
        cursor = page.next_cursor;
    }
}

fn print_json(value: &impl Serialize) -> CliResult<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn confirmed() -> io::Result<bool> {
    let mut input = String::new();
    io::stdin().lock().take(8).read_line(&mut input)?;
    Ok(matches!(input.as_str(), "yes" | "yes\n" | "yes\r\n"))
}

fn print_event(event: &Event) -> CliResult<()> {
    let durability = match event.durability {
        Durability::Durable => "durable",
        Durability::Transient => "transient",
    };
    print_json(&serde_json::json!({
        "event_id": event.event_id,
        "event_type": event.event_type,
        "event_version": event.event_version,
        "durability": durability,
        "session_id": event.session_id.as_str(),
        "turn_id": event.turn_id,
        "sequence": event.sequence,
        "stream_sequence": event.stream_sequence,
        "cursor": event.cursor.as_ref().map(ToString::to_string),
        "payload": event.payload,
        "payload_digest": event.payload_digest,
        "occurred_at": event.occurred_at,
    }))
}
