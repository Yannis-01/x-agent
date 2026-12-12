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
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(runtime.health_observer().snapshot().active_fibers, 11);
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
