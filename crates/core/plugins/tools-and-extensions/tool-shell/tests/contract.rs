//! The factory refuses components that belong to another logical plugin.

use codeagent_plugin_tool_shell::Factory;

struct Foreign;
impl cordis_plugin_sdk::Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::convert::Infallible;
    fn name(&self) -> &str {
        "test.foreign"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }
    async fn apply(
        &self,
        _: cordis_plugin_sdk::PluginRunContext,
        _: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        Ok(())
    }
}

#[tokio::test]
async fn factory_rejects_components_from_another_logical_plugin() {
    let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    match Factory.activate(&context, Foreign, ()).await {
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput),
        Ok(_) => panic!("foreign component must be refused"),
    }
}
