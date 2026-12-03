//! Logical Permission plugin identity and factory ownership.

use codeagent_plugin_cli_permission_commands::{DESCRIPTOR, Factory, PLUGIN_ID};
use cordis_plugin_sdk::{Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io};

struct Foreign;

impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.foreign"
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        panic!("foreign plugin must not be prepared")
    }
    async fn apply(&self, _: PluginRunContext, _: &()) -> io::Result<()> {
        panic!("foreign plugin must not be applied")
    }
}

#[tokio::test]
async fn sdv_permission_factory_owns_one_logical_plugin() {
    assert_eq!(PLUGIN_ID, "cli_permission_commands");
    assert_eq!(DESCRIPTOR.domain, "interfaces-and-services");
    assert_eq!(
        DESCRIPTOR.crate_name,
        Some("codeagent_plugin_cli_permission_commands")
    );
    assert!(DESCRIPTOR.delivered);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let result = Factory.activate(&runtime.context(), Foreign, ()).await;
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidInput);
}
