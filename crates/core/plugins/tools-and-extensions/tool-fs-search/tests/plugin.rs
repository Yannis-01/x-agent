//! Cordis adapter acceptance for the Glob and Grep registrations.

#[path = "support/directory.rs"]
#[allow(dead_code)]
mod directory;
#[path = "plugin/glob.rs"]
mod glob;
#[path = "support/grep_engine.rs"]
mod grep_support;
#[path = "plugin/grep_tool.rs"]
mod grep_tool;
#[path = "support/grep_tool.rs"]
mod grep_tool_support;
#[path = "support/runtime.rs"]
mod runtime_support;
#[path = "plugin/suite.rs"]
mod suite;
#[path = "support/glob.rs"]
mod support;

#[tokio::test]
async fn search_plugin_factory_reports_its_logical_plugin_identity() {
    let factory = codeagent_plugin_tool_fs_search::Factory;
    assert_eq!(factory.descriptor().plugin_id, "tool_fs_search");
    assert_eq!(codeagent_plugin_tool_fs_search::PLUGIN_ID, "tool_fs_search");
}
