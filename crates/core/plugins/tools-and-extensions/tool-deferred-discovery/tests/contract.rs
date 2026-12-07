//! Definition contract and wrong-owner construction checks.
#[path = "support/fixture.rs"]
mod fixture;

use codeagent_plugin_tool_deferred_discovery::{
    EXECUTE_TOOL_DESCRIPTION, EXECUTE_TOOL_NAME, EXECUTE_TOOL_SEARCH_HINT, TOOL_SEARCH_DESCRIPTION,
    TOOL_SEARCH_NAME,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io};
use tool_execution_contracts::ToolName;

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
    let error = codeagent_plugin_tool_deferred_discovery::Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn definitions_use_the_spec_names_schemas_and_hints() {
    assert_eq!(TOOL_SEARCH_NAME, "ToolSearch");
    assert_eq!(EXECUTE_TOOL_NAME, "ExecuteTool");
    assert_eq!(
        codeagent_plugin_tool_deferred_discovery::model::tool_search_input_schema()["required"],
        serde_json::json!(["query"])
    );
    assert_eq!(
        codeagent_plugin_tool_deferred_discovery::model::execute_tool_input_schema()["required"],
        serde_json::json!(["tool_name", "params"])
    );
    assert!(TOOL_SEARCH_DESCRIPTION.contains("select:"));
    assert!(EXECUTE_TOOL_DESCRIPTION.contains("ToolSearch"));
    assert_eq!(
        EXECUTE_TOOL_SEARCH_HINT,
        "execute run invoke call a deferred tool by name with parameters"
    );
    assert_eq!(
        ToolName::new(EXECUTE_TOOL_NAME).unwrap().as_str(),
        "ExecuteTool"
    );
}

#[tokio::test]
async fn search_then_execute_round_trip_through_the_runtime() {
    let fixture = fixture::Fixture::new(vec![fixture::DeferredTool {
        name: "EchoTool",
        description: "Echo the text back",
        search_hint: "repeat text",
    }])
    .await;
    let config = codeagent_plugin_tool_deferred_discovery::DeferredToolsConfig::from_authority(
        &fixture.authority,
    );
    let _registrations = codeagent_plugin_tool_deferred_discovery::register(
        &fixture.discovery,
        &fixture.service,
        &config,
    )
    .unwrap();

    let search = fixture
        .call(
            "ToolSearch",
            serde_json::json!({ "query": "echo" }),
            "session",
        )
        .await;
    assert_eq!(search["matches"], serde_json::json!(["EchoTool"]));
    assert!(
        fixture.visible("session").contains(&"EchoTool".to_owned()),
        "the hit lights the session projection"
    );

    let executed = fixture
        .call(
            "ExecuteTool",
            serde_json::json!({ "tool_name": "EchoTool", "params": { "text": "hi" } }),
            "session",
        )
        .await;
    assert_eq!(executed["result"]["echo"]["text"], "hi");
}
