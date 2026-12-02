use super::*;
use cmdline_contracts::AppReady;

#[tokio::test]
async fn product_cli_registers_commands_before_ready_and_retires_them_on_shutdown() {
    let mut runtime = BuiltinRuntime::new();
    let (exit, _requests) = AppExit::channel();
    let (_ready, state) = ReadyController::channel();
    let (_interrupt, interrupted) = watch::channel(false);
    let host = CmdlineHostConfig::new(Vec::new(), exit, state);
    assemble(
        &mut runtime,
        host,
        "1.2.3",
        TrustedCoreComposition::default(),
        interrupted,
    )
    .await
    .unwrap();
    assert_eq!(runtime.health_observer().snapshot().active_fibers, 4);
    assert_eq!(
        runtime.service::<AppReady>().unwrap().status(),
        cmdline_contracts::ReadyStatus::Starting
    );
    let registry = runtime.service::<CommandRegistry>().unwrap();
    assert!(registry.find("flag.version").is_some());
    assert!(registry.find("flag.help").is_some());
    for command in [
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
}
