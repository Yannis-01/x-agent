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
    let mut runtime = BuiltinRuntime::new();
    let (exit, _requests) = AppExit::channel();
    let (_ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(Vec::new(), exit, state);
    let login = LoginInterruption::new();
    assemble(
        &mut runtime,
        host,
        "1.2.3",
        CommandOptions::default(),
        Arc::new(AtomicBool::new(false)),
        &login,
    )
    .await
    .unwrap();
    // The full CLI also hosts the management command groups added after the
    // original eleven-plugin bootstrap. The default terminal has its own test.
    assert_eq!(runtime.health_observer().snapshot().active_fibers, 28);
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
    assert!(registry.find("flag.version").is_some());
    assert!(registry.find("flag.help").is_some());
    assert!(registry.find("serve").is_some());
    assert!(runtime.service::<ServerLaunchService>().is_ok());
    for command in [
        "auth.login",
        "auth.status",
        "auth.logout",
        "platform-login.login",
        "platform-login.status",
        "platform-login.logout",
    ] {
        assert!(registry.find(command).is_some());
    }
    runtime.shutdown().await.unwrap();
    assert!(registry.list().is_empty());
    assert!(runtime.service::<CmdlineArgs>().is_err());
    assert!(runtime.service::<CommandRegistry>().is_err());
    assert!(runtime.service::<ServerLaunchService>().is_err());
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
