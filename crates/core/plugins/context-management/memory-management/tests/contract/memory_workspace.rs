//! Contract checks for the memory-workspace service slot and API adapter.
use codeagent_plugin_memory_management::memory_workspace::MemoryWorkspace;
use context_management_contracts::memory::{
    MemoryWorkspaceApi, MemoryWorkspaceService, ScanOptions,
};
use cordis_plugin_sdk::Service;

/// SDV for MemoryWorkspaceService slot identity and API adapter behavior.
/// # Brief
/// The workspace service implements the public API contract and publishes
/// under its documented slot name.
#[test]
fn memory_workspace_service_slot_and_api_contract() {
    assert_eq!(MemoryWorkspaceService::NAME, "codeagent.memory.workspace");
    let directory = tempfile::tempdir().unwrap();
    let workspace = MemoryWorkspace::new(Default::default());
    let prompt = MemoryWorkspaceApi::build_memory_prompt(
        &workspace,
        directory.path().to_str().unwrap(),
        "auto memory",
    );
    assert!(prompt.contains("What NOT to save"));
    assert_eq!(
        workspace
            .resolve_memory_dir(directory.path().to_str().unwrap())
            .unwrap(),
        workspace
            .config()
            .auto_memory_dir(directory.path().to_str().unwrap())
            .to_string_lossy()
    );
}

/// SDV for complete MemoryWorkspaceService delegation.
/// # Brief
/// Every MemoryWorkspaceApi method, including scan/resolve/tool gate, is
/// reachable through the service slot wrapper and matches the direct API.
#[test]
fn memory_workspace_service_forwards_all_api_methods() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path().to_str().unwrap();
    let workspace = MemoryWorkspace::new(Default::default());
    let service = MemoryWorkspaceService::new(Box::new(workspace.clone()));
    assert_eq!(
        service.list_memory_files(dir, None, None).unwrap().total,
        workspace.list_memory_files(dir, None, None).unwrap().total
    );
    assert_eq!(
        service.resolve_memory_dir(dir).unwrap(),
        workspace.resolve_memory_dir(dir).unwrap()
    );
    let options = ScanOptions::default();
    assert_eq!(
        service.scan_memory_files(dir, &options).unwrap(),
        workspace.scan_memory_files(dir, &options).unwrap()
    );
    let input = serde_json::json!({"file_path": dir});
    assert_eq!(
        service.can_use_tool("Read", &input, dir),
        workspace.can_use_tool("Read", &input, dir)
    );
    assert_eq!(
        service.build_memory_prompt(dir, "auto memory"),
        workspace.build_memory_prompt(dir, "auto memory")
    );
    assert_eq!(
        service.is_memory_file(dir).unwrap(),
        workspace.is_memory_file(dir).unwrap()
    );
    let missing = directory.path().join("missing.md");
    let missing_name = missing.to_str().unwrap();
    assert!(service.get_memory_file(dir, missing_name).is_err());
    assert!(service.delete_memory_file(dir, missing_name).is_err());
}
