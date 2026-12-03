use codeagent_plugin_cli_integration::{CliIntegrationPlugin, Factory};
use cordis_plugin_sdk::Runtime;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use core_contracts::runtime_diagnostics::CoreCliCommand;
use core_runtime_services::CliCommandsService;
use std::ffi::OsStr;
#[tokio::test]
async fn command_dispatch_is_published_once_and_stale_views_do_not_dispatch() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, CliIntegrationPlugin, ())
        .await
        .unwrap();
    let commands = ctx
        .reflect()
        .get::<CliCommandsService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(
        commands.classify(Some(OsStr::new("install-plugin"))),
        Some(CoreCliCommand::InstallPlugin)
    );
    assert_eq!(
        commands.classify(Some(OsStr::new("service-stop"))),
        Some(CoreCliCommand::Service)
    );
    assert_eq!(
        commands.classify(Some(OsStr::new("--data-dir"))),
        Some(CoreCliCommand::Serve)
    );
    activation.deactivate().await.unwrap();
    assert!(commands.classify(None).is_none());
}
