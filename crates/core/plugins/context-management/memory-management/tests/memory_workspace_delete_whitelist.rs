//! Delete whitelist scope under a REMOTE memory base.

use std::{fs, path::PathBuf};

use codeagent_plugin_memory_management::memory_workspace::{
    MemorySettings, MemoryWorkspaceConfig, is_deletable_memory_path,
};

fn remote_config(root: &std::path::Path) -> (MemoryWorkspaceConfig, PathBuf, PathBuf) {
    let home = root.join("home");
    let remote = root.join("remote-memory");
    let local_auto = root.join("local-auto-memory");
    let project = root.join("project");
    for directory in [&home, &remote, &local_auto, &project] {
        fs::create_dir_all(directory).unwrap();
    }
    let config = MemoryWorkspaceConfig {
        home_dir: Some(home),
        memory_base: Some(remote),
        remote_memory_base: true,
        auto_memory_dir: Some(local_auto.clone()),
        managed_dir: None,
        additional_directories: Vec::new(),
        additional_assets_dir: None,
        include_external: false,
        settings: MemorySettings::default(),
    };
    (config, local_auto, project)
}

#[test]
fn remote_memory_base_keeps_local_auto_and_project_agent_memory_deletable() {
    let root = tempfile::tempdir().unwrap();
    let (config, local_auto, project) = remote_config(root.path());
    let directory = project.to_string_lossy().into_owned();

    let local_auto_file = local_auto.join("topic.md");
    let project_agent_file = project.join(".cac/agent-memory/a/topic.md");
    assert!(is_deletable_memory_path(
        local_auto_file.to_str().unwrap(),
        &directory,
        &config
    ));
    assert!(is_deletable_memory_path(
        project_agent_file.to_str().unwrap(),
        &directory,
        &config
    ));
}

#[test]
fn remote_memory_base_still_rejects_paths_under_the_remote_mount() {
    let root = tempfile::tempdir().unwrap();
    let (config, _local_auto, project) = remote_config(root.path());
    let directory = project.to_string_lossy().into_owned();
    let remote_auto_file = config.memory_base().join("projects/demo/memory/topic.md");
    let remote_agent_file = config.memory_base().join("agent-memory/a/topic.md");

    assert!(!is_deletable_memory_path(
        remote_auto_file.to_str().unwrap(),
        &directory,
        &config
    ));
    assert!(!is_deletable_memory_path(
        remote_agent_file.to_str().unwrap(),
        &directory,
        &config
    ));
}
