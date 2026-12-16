//! 工厂拒绝属于其他逻辑插件的组件。

use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use language_service_contracts::LanguageServiceSlot;
use std::{convert::Infallible, io, sync::Arc};

struct Foreign;

impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.foreign.component"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        panic!("foreign component must not be prepared")
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), io::Error> {
        panic!("foreign component must not be applied")
    }
}

#[tokio::test]
async fn factory_rejects_a_component_from_another_logical_owner_before_prepare() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = codeagent_plugin_language_service::Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn the_factory_publishes_the_service_slot_of_its_logical_plugin() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let directory = tempfile::tempdir().unwrap();
    let launcher = Arc::new(NoServers);
    let activation = codeagent_plugin_language_service::Factory
        .activate(
            &context,
            codeagent_plugin_language_service::LanguageServicePlugin,
            codeagent_plugin_language_service::LanguageServiceConfig {
                directory: Arc::from(directory.path()),
                launcher,
            },
        )
        .await
        .unwrap();
    let slot = context
        .reflect()
        .get::<LanguageServiceSlot>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .expect("the service slot is published");
    assert_eq!(
        slot.0.is_connected(&directory.path().join("lib.rs")).await,
        false
    );
    activation.deactivate().await.unwrap();
}

/// 从不启动服务器的启动器：这里只验证装配，不验证协议。
struct NoServers;

impl language_service_contracts::ServerLauncher for NoServers {
    fn launch(
        &self,
        _request: &language_service_contracts::ServerRequest,
    ) -> language_service_contracts::ServerLaunchFuture<'_> {
        Box::pin(async {
            Err(language_service_contracts::ServerLaunchError {
                message: "no server is configured for this test".to_owned(),
            })
        })
    }
}
