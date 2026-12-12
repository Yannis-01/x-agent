//! The factory refuses components that belong to another logical plugin.
use codeagent_plugin_tool_web::Factory;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io};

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
        panic!("foreign component must be applied")
    }
}

#[tokio::test]
async fn factory_rejects_a_component_from_another_logical_owner_before_prepare() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

fn extraneous_marker() {}
