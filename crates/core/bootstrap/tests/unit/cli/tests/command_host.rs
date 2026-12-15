use super::*;
use crate::cli::platform_login::LoginInterruption;
use cmdline_contracts::AppReady;
use codeagent_plugin_cli_serve_commands::ServerLaunchService;
use std::{
    process::ExitCode,
    sync::{Arc, atomic::AtomicBool},
};

#[test]
fn existing_hosts_keep_their_compile_time_build_identity() {
    let build = CommandOptions::default().build;
    assert_eq!(build.commit_id, option_env!("CODEAGENT_BUILD_COMMIT"));
    assert_eq!(build.build_time, option_env!("CODEAGENT_BUILD_TIME"));
}

#[test]
fn shared_terminal_selection_preserves_explicit_commands_and_private_settings() {
    let mut options = CommandOptions {
        with_tui: true,
        ..Default::default()
    };
    assert!(is_default_shared_terminal(&[], &options));
    for command in ["--standalone", "--help", "serve", "-p", "hello"] {
        assert!(!is_default_shared_terminal(&[command.into()], &options));
    }
    let mut args = vec!["--settings".into(), "{}".into()];
    prepare_settings(&mut args, &mut options).unwrap();
    assert!(args.is_empty());
    assert!(!is_default_shared_terminal(&args, &options));
    assert!(!is_default_shared_terminal(&[], &CommandOptions::default()));
}

#[tokio::test]
async fn default_shared_terminal_registers_and_retires_only_its_command_hosts() {
    let mut runtime = BuiltinRuntime::new();
    let (exit, _requests) = AppExit::channel();
    let (_ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(Vec::new(), exit, state);
    let login = LoginInterruption::new();
    assemble(
        &mut runtime,
        host,
        "1.2.3",
        CommandOptions {
            with_tui: true,
            ..Default::default()
        },
        Arc::new(AtomicBool::new(false)),
        &login,
        Default::default(),
    )
    .await
    .unwrap();
    let registry = runtime.service::<CommandRegistry>().unwrap();
    assert!(registry.find("tui").is_some());
    assert!(registry.find("auth.login").is_some());
    assert!(registry.find("platform-login.status").is_some());
    assert!(registry.find("serve").is_none());
    assert!(runtime.service::<ServerLaunchService>().is_err());
    assert_eq!(
        runtime.service::<AppReady>().unwrap().status(),
        cmdline_contracts::ReadyStatus::Starting
    );
    runtime.shutdown().await.unwrap();
    assert!(registry.list().is_empty());
    assert!(runtime.service::<CommandRegistry>().is_err());
}

#[tokio::test]
async fn product_cli_registers_commands_before_ready_and_retires_them_on_shutdown() {
    for with_tui in [false, true] {
        check_command_lifecycle(with_tui).await;
    }
}

async fn check_command_lifecycle(with_tui: bool) {
    let mut runtime = BuiltinRuntime::new();
    let (exit, _requests) = AppExit::channel();
    let (_ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(vec!["--help".into()], exit, state);
    let login = LoginInterruption::new();
    assemble(
        &mut runtime,
        host,
        "1.2.3",
        CommandOptions {
            with_tui,
            ..Default::default()
        },
        Arc::new(AtomicBool::new(false)),
        &login,
        Default::default(),
    )
    .await
    .unwrap();
    // Keep the original handles so teardown cannot pass by dropping the runtime's mount list.
    let observer = runtime.health_observer();
    let mounted = observer.snapshot();
    assert_eq!(mounted.pending_fibers, 0);
    assert_eq!(mounted.transitioning_fibers, 0);
    assert_eq!(mounted.unavailable_fibers, 0);
    let login_cli = PluginId::from("identity_and_credentials.platform_login_cli");
    assert_eq!(
        runtime.settled_state(&login_cli).await.unwrap(),
        Some(FiberState::Active)
    );
    assert_eq!(
        runtime.service::<AppReady>().unwrap().status(),
        cmdline_contracts::ReadyStatus::Starting
    );
    let registry = runtime.service::<CommandRegistry>().unwrap();
    assert_eq!(registry.find("tui").is_some(), with_tui);
    assert!(runtime.service::<CmdlineArgs>().is_ok());
    assert!(runtime.service::<ServerLaunchService>().is_ok());
    assert!(runtime.service::<HeadlessService>().is_ok());
    for command in [
        "flag.version",
        "flag.help",
        "flag.health_check",
        "serve",
        "headless.print",
        "generate",
        "plugin.validate",
        "plugin.list",
        "mcp.list",
        "agents.list",
        "skills.list",
        "command.list",
        "sessions.list",
        "models",
        "update",
        "auth.login",
        "auth.status",
        "auth.logout",
        "platform-login.login",
        "platform-login.status",
        "platform-login.logout",
    ] {
        assert!(
            registry.find(command).is_some(),
            "missing command {command}"
        );
    }
    runtime.shutdown().await.unwrap();
    let retired = observer.snapshot();
    assert_eq!(retired.active_fibers, 0);
    assert_eq!(retired.pending_fibers, 0);
    assert_eq!(retired.transitioning_fibers, 0);
    assert_eq!(retired.unavailable_fibers, mounted.active_fibers);
    assert!(registry.list().is_empty());
    assert!(runtime.service::<AppReady>().is_err());
    assert!(runtime.service::<HeadlessService>().is_err());
    assert!(runtime.service::<CmdlineArgs>().is_err());
    assert!(runtime.service::<CommandRegistry>().is_err());
    assert!(runtime.service::<ServerLaunchService>().is_err());
}

#[tokio::test]
async fn implicit_product_tui_keeps_dispatch_and_login_without_explicit_commands() {
    let mut runtime = BuiltinRuntime::new();
    let (exit, _requests) = AppExit::channel();
    let (_ready, state) = ReadyController::channel();
    let login = LoginInterruption::new();
    assemble(
        &mut runtime,
        CmdlineHostConfig::new(Vec::new(), exit, state),
        "1.2.3",
        CommandOptions {
            with_tui: true,
            ..Default::default()
        },
        Arc::new(AtomicBool::new(false)),
        &login,
        Default::default(),
    )
    .await
    .unwrap();

    assert_eq!(
        runtime.service::<AppReady>().unwrap().status(),
        cmdline_contracts::ReadyStatus::Starting
    );
    let args = runtime.service::<CmdlineArgs>().unwrap();
    let registry = runtime.service::<CommandRegistry>().unwrap();
    let commands = registry.list();
    let invocation = cli_framework::InvocationParser::parse(
        args.as_slice(),
        &commands,
        cli_framework::OutputFormat::Text,
    )
    .unwrap();
    assert_eq!(invocation.intent.id, "tui");
    assert!(!PUBLIC_COMMAND_IDS.contains(&invocation.intent.id.as_str()));
    for id in [
        "auth.login",
        "auth.status",
        "auth.logout",
        "platform-login.login",
        "platform-login.status",
        "platform-login.logout",
    ] {
        assert!(registry.find(id).is_some(), "missing command {id}");
    }
    assert!(commands.iter().all(|command| command.id == "tui"
        || command.id.starts_with("auth.")
        || command.id.starts_with("platform-login.")));
    assert!(runtime.service::<HeadlessService>().is_err());
    assert!(runtime.service::<ServerLaunchService>().is_err());
    assert!(runtime.service::<PluginManagerService>().is_err());
    assert!(runtime.service::<ModelService>().is_err());
    assert!(runtime.service::<SessionService>().is_err());

    runtime.shutdown().await.unwrap();
    assert!(registry.list().is_empty());
    assert!(runtime.service::<CommandRegistry>().is_err());
    assert!(runtime.service::<AppReady>().is_err());
}

#[tokio::test]
async fn host_status_is_read_only_for_native_and_embedded_dispatch() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("absent");
    let args = [
        OsString::from("host"),
        OsString::from("status"),
        OsString::from("--data-dir"),
        dir.clone().into_os_string(),
    ];
    // The native entry must handle management commands before creating its own runtime.
    let code = crate::cli::run_main(
        args.iter().cloned(),
        Some("1.2.3"),
        None,
        CommandOptions {
            with_tui: true,
            ..Default::default()
        },
    );
    assert_eq!(code, ExitCode::SUCCESS);
    assert!(!dir.exists());
    assert_eq!(crate::cli::dispatch(args, "1.2.3").await.unwrap(), 0);
    assert!(!dir.exists());
}

/// UT for update task preflight.
/// # Brief
/// Missing update arguments exit before trying to start a nested runtime.
#[tokio::test]
async fn ut_prepare_update_task_remains_synchronous() {
    let args = [OsString::from("--prepare-update-task")];
    let code = crate::cli::run_main(
        args.into_iter(),
        Some("1.2.3"),
        None,
        CommandOptions::default(),
    );
    assert_eq!(code, ExitCode::from(2));
}
