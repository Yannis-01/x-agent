use super::*;
use cmdline_contracts::AppReady;
use codeagent_plugin_cli_serve_commands::ServerLaunchService;

#[tokio::test]
async fn product_cli_registers_commands_before_ready_and_retires_them_on_shutdown() {
    let mut runtime = BuiltinRuntime::new();
    let (exit, _requests) = AppExit::channel();
    let (_ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(Vec::new(), exit, state);
    assemble(&mut runtime, host, "1.2.3").await.unwrap();
    assert_eq!(runtime.health_observer().snapshot().active_fibers, 5);
    assert_eq!(
        runtime.service::<AppReady>().unwrap().status(),
        cmdline_contracts::ReadyStatus::Starting
    );
    let registry = runtime.service::<CommandRegistry>().unwrap();
    assert!(registry.find("flag.version").is_some());
    assert!(registry.find("flag.help").is_some());
    assert!(registry.find("serve").is_some());
    assert!(runtime.service::<ServerLaunchService>().is_ok());
    runtime.shutdown().await.unwrap();
    assert!(registry.list().is_empty());
    assert!(runtime.service::<CmdlineArgs>().is_err());
    assert!(runtime.service::<CommandRegistry>().is_err());
    assert!(runtime.service::<ServerLaunchService>().is_err());
}
