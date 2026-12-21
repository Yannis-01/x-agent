use std::path::PathBuf;

use super::*;
use crate::memory_workspace::{MemoryWorkspace, MemoryWorkspaceConfig};

#[test]
fn resolve_prefers_workspace_service_then_settings_and_tilde() {
    let workspace_dir = PathBuf::from("workspace-memory-test");
    let workspace = MemoryWorkspace::new(MemoryWorkspaceConfig {
        auto_memory_dir: Some(workspace_dir.clone()),
        ..MemoryWorkspaceConfig::default()
    });
    let service = MemoryWorkspaceService::new(Box::new(workspace));
    let resolved = resolve_memory_dir(Some(&service), "project-dir", Some("settings-memory-test"));
    assert_eq!(PathBuf::from(resolved), workspace_dir);

    let fallback = resolve_memory_dir(None, "project-dir", Some("settings-memory-test"));
    assert_eq!(
        PathBuf::from(fallback),
        PathBuf::from("settings-memory-test")
    );

    let tilde = resolve_memory_dir(None, "project-dir", Some("~/custom-memory"));
    let expected = std::env::home_dir()
        .unwrap_or_default()
        .join("custom-memory");
    assert_eq!(PathBuf::from(tilde), expected);
}
