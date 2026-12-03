use super::*;
use crate::cli::platform_login::LoginInterruption;
use cmdline_contracts::AppReady;
use codeagent_plugin_cli_serve_commands::ServerLaunchService;
use std::{
    process::ExitCode,
    sync::{Arc, atomic::AtomicBool},
};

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
        Arc::new(AtomicBool::new(false)),
        &login,
    )
    .await
    .unwrap();
    assert_eq!(runtime.health_observer().snapshot().active_fibers, 6);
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
/// Missing update arguments exit before the command runner is invoked.
#[test]
fn ut_prepare_update_task_skips_async_runner() {
    let args = [OsString::from("--prepare-update-task")].into_iter();
    let code = crate::cli::run_main_with_runner(args, Some("1.2.3"), |_| {
        panic!("update task preparation must run synchronously");
    });
    assert_eq!(code, ExitCode::from(2));
}

/// UT for the legacy executable's exit codes.
/// # Brief
/// Preserve command errors with a leading output flag and the service error code for serve.
#[test]
fn ut_legacy_entry_preserves_command_and_service_error_codes() {
    for (args, expected) in [
        (&["auth", "status"][..], 2),
        (
            &["--output-format", "json", "platform-login", "status"][..],
            2,
        ),
        (&["--output-format=json", "auth", "status"][..], 2),
        (&["serve"][..], 1),
    ] {
        let code = crate::cli::run_main_with_runner(
            args.iter().copied().map(OsString::from),
            None,
            |_| Err(io::Error::other("test runtime error")),
        );
        assert_eq!(code, ExitCode::from(expected));
    }
}
