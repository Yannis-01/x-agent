//! SDV for memory-global contract slot and factory ownership.
use codeagent_plugin_memory_management::memory_global::{DESCRIPTOR, PLUGIN_ID};
use context_management_contracts::memory::MemoryGlobalService;
use cordis_plugin_sdk::Service;

#[test]
fn descriptor_and_service_slot_identity() {
    assert_eq!(PLUGIN_ID, "memory_management");
    assert_eq!(DESCRIPTOR.plugin_id, "memory_management");
    assert_eq!(MemoryGlobalService::NAME, "codeagent.memory.global");
}
