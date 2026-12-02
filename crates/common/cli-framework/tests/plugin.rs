//! Assembly and command execution ordering.

mod support;

use cli_framework::{CliConfig, CliPlugin};
use cmdline_contracts::{AppReady, CommandRegistry, ReadyStatus};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use support::{Fixture, GroupPlugin, inspect, register};

#[tokio::test]
async fn sdv_ready_gates_execution() {
    let mut fixture = Fixture::new(&["inspect", "show", "x"]).await;
    let cli = fixture
        .root
        .plugin(CliPlugin, CliConfig::new(fixture.output()))
        .await
        .unwrap();
    assert!(fixture.root.get::<CommandRegistry>().is_ok());
    let group = fixture
        .root
        .plugin(GroupPlugin, vec![inspect()])
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), &mut fixture.exit)
            .await
            .is_err()
    );
    assert!(fixture.stdout.text().is_empty());
    assert!(fixture.ready.commit());
    assert_eq!(fixture.exit_code().await, 0);
    assert_eq!(fixture.stdout.text(), "x\n");
    group.dispose().await.unwrap();
    cli.dispose().await.unwrap();
}

#[tokio::test]
async fn sdv_failed_startup() {
    let mut fixture = Fixture::new(&["inspect", "show", "x"]).await;
    let cli = fixture
        .root
        .plugin(CliPlugin, CliConfig::new(fixture.output()))
        .await
        .unwrap();
    let failed = fixture.root.plugin(FailsAfterRegistration, ()).await;
    assert!(
        failed
            .err()
            .unwrap()
            .to_string()
            .contains("failed fixture startup")
    );
    let registry = fixture.root.get::<CommandRegistry>().unwrap();
    let ready = fixture.root.get::<AppReady>().unwrap();
    assert!(fixture.ready.fail());
    assert_eq!(
        ready
            .call_async(|lease, _| async move { lease.call_async(|service| service.wait()).await })
            .await
            .unwrap(),
        ReadyStatus::Failed
    );
    assert!(
        registry
            .call(|registry, _| registry.list().is_empty())
            .unwrap()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), &mut fixture.exit)
            .await
            .is_err()
    );
    assert!(fixture.stdout.text().is_empty());
    cli.dispose().await.unwrap();
}

struct FailsAfterRegistration;

impl Plugin for FailsAfterRegistration {
    type Config = ();
    type Input = ();
    type PrepareError = std::io::Error;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "register-then-fail"
    }
    fn prepare(&self, _: ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<CommandRegistry>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), Self::ApplyError> {
        register(&ctx, vec![inspect()], support::Echo)?;
        Err(std::io::Error::other("failed fixture startup"))
    }
}
