//! Contract tests for the single memory_management logical plugin.

#[test]
fn memory_management_descriptor_matches_catalog() {
    assert_eq!(
        codeagent_plugin_memory_management::PLUGIN_ID,
        "memory_management"
    );
    assert_eq!(
        codeagent_plugin_memory_management::DESCRIPTOR.plugin_id,
        "memory_management"
    );
    assert_eq!(
        codeagent_plugin_memory_management::DESCRIPTOR.crate_name,
        Some("codeagent_plugin_memory_management")
    );
}

#[path = "contract/memory_global.rs"]
mod memory_global;
#[path = "contract/memory_index.rs"]
mod memory_index;
#[path = "contract/memory_index_fts5.rs"]
mod memory_index_fts5;
#[path = "contract/memory_stats.rs"]
mod memory_stats;
#[path = "contract/memory_workspace.rs"]
mod memory_workspace;
