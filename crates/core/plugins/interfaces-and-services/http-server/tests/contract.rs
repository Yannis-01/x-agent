//! Wrong-owner construction is rejected before prepare can perform any work.
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io};

#[test]
fn descriptor_owns_the_http_server_logical_plugin() {
    let descriptor = codeagent_plugin_http_server::Factory.descriptor();
    assert_eq!(descriptor.plugin_id, "http_server");
    assert_eq!(descriptor.crate_name, Some("codeagent_plugin_http_server"));
}

struct Foreign;
impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.foreign.component"
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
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
    let error = codeagent_plugin_http_server::Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}
