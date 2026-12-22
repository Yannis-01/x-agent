//! SDV for memory-global discovery, prompt assembly and managed protection.
use std::{fs, path::Path};

use codeagent_plugin_memory_management::memory_global::{MemoryGlobal, MemoryGlobalConfig};
use context_management_contracts::memory::{MemoryGlobalApi, MemoryType};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn config(home: &Path) -> MemoryGlobalConfig {
    MemoryGlobalConfig {
        home_dir: Some(home.to_path_buf()),
        memory_base: Some(home.join(".cac")),
        managed_dir: Some(home.join(".cac/managed")),
        include_external: false,
        user_settings_enabled: true,
    }
}

#[test]
fn discovers_managed_then_user_and_skips_malformed() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    write(
        &home.join(".cac/managed/AGENTS.md"),
        "managed instructions\n",
    );
    write(&home.join(".cac/managed/rules/m.md"), "managed rule\n");
    write(&home.join(".cac/AGENTS.md"), "user instructions\n");
    write(
        &home.join(".cac/rules/u.md"),
        "---\ndescription: user rule\npaths: [\"src/**\"]\n---\nuser rule body\n",
    );
    write(
        &home.join(".cac/rules/broken.md"),
        "---\ntype: [unterminated\n---\nbroken\n",
    );
    let global = MemoryGlobal::new(config(home));
    let files = global.list_global_memories(None).unwrap();
    let names: Vec<String> = files
        .iter()
        .map(|file| {
            Path::new(&file.path)
                .strip_prefix(home)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(
        names,
        vec![
            ".cac/managed/AGENTS.md",
            ".cac/managed/rules/m.md",
            ".cac/AGENTS.md",
            ".cac/rules/u.md",
        ]
    );
    assert_eq!(files[0].r#type, MemoryType::Managed);
    assert_eq!(files[2].r#type, MemoryType::User);
    assert_eq!(files[0].content, "managed instructions");
    assert_eq!(files[3].content, "user rule body");
    assert_eq!(files[3].globs.as_deref(), Some(&["src/**".to_string()][..]));
}

#[test]
fn includes_follow_approval_rules_and_user_gate() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    write(
        &home.join(".cac/managed/AGENTS.md"),
        "managed\n@include external managed-extra.md\n",
    );
    write(
        &home.join(".cac/managed/managed-extra.md"),
        "managed extra\n",
    );
    write(
        &home.join(".cac/AGENTS.md"),
        "user\n@include external user-extra.md\n",
    );
    write(&home.join(".cac/user-extra.md"), "user extra\n");
    let global = MemoryGlobal::new(config(home));
    let files = global.list_global_memories(None).unwrap();
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    assert!(paths.iter().any(|path| path.ends_with("user-extra.md")));
    assert!(!paths.iter().any(|path| path.ends_with("managed-extra.md")));
    let included = files
        .iter()
        .find(|file| file.path.ends_with("user-extra.md"))
        .unwrap();
    assert_eq!(included.content, "user extra");
    assert!(included.parent.is_some());

    let mut allowed = config(home);
    allowed.include_external = true;
    let files = MemoryGlobal::new(allowed)
        .list_global_memories(None)
        .unwrap();
    assert!(
        files
            .iter()
            .any(|file| file.path.ends_with("managed-extra.md"))
    );

    let mut disabled = config(home);
    disabled.user_settings_enabled = false;
    let files = MemoryGlobal::new(disabled)
        .list_global_memories(None)
        .unwrap();
    assert!(files.iter().all(|file| file.r#type == MemoryType::Managed));
}

#[test]
fn approval_override_gates_non_user_external_includes_only() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    write(
        &home.join(".cac/managed/AGENTS.md"),
        "managed\n@include external managed-extra.md\n",
    );
    write(
        &home.join(".cac/managed/managed-extra.md"),
        "managed extra\n",
    );
    write(
        &home.join(".cac/AGENTS.md"),
        "user\n@include external user-extra.md\n",
    );
    write(&home.join(".cac/user-extra.md"), "user extra\n");
    let global = MemoryGlobal::new(config(home));
    let denied = global
        .list_global_memories_with_approval(None, Some(false))
        .unwrap();
    assert!(
        denied
            .iter()
            .any(|file| file.path.ends_with("user-extra.md"))
    );
    assert!(
        !denied
            .iter()
            .any(|file| file.path.ends_with("managed-extra.md"))
    );
    let allowed = global
        .list_global_memories_with_approval(None, Some(true))
        .unwrap();
    assert!(
        allowed
            .iter()
            .any(|file| file.path.ends_with("user-extra.md"))
    );
    assert!(
        allowed
            .iter()
            .any(|file| file.path.ends_with("managed-extra.md"))
    );
    let section = global.build_agents_md_section_with_approval(None, Some(true));
    assert!(section.contains("managed extra"));
    assert!(section.contains("user extra"));
    let denied_section = global.build_agents_md_section_with_approval(None, Some(false));
    assert!(!denied_section.contains("managed extra"));
    assert!(denied_section.contains("user extra"));
}

#[test]
fn builds_agents_md_section_and_reads_single_file() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    write(
        &home.join(".cac/managed/AGENTS.md"),
        "managed instructions\n",
    );
    write(&home.join(".cac/AGENTS.md"), "user instructions\n");
    let global = MemoryGlobal::new(config(home));
    let section = global.build_agents_md_section(None);
    assert!(section.contains("managed instructions"));
    assert!(section.contains("user instructions"));
    assert!(section.find("managed instructions") < section.find("user instructions"));

    let absolute = home.join(".cac/AGENTS.md").to_string_lossy().into_owned();
    let file = global.get_global_memory(None, &absolute).unwrap();
    assert_eq!(file.content, "user instructions");
    let error = global.get_global_memory(None, "../escape.md").unwrap_err();
    assert!(matches!(
        error,
        context_management_contracts::memory::MemoryError::PathForbidden(_)
    ));
}

#[test]
fn managed_path_protection_normalizes_traversal() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let global = MemoryGlobal::new(config(home));
    let managed = home.join(".cac/managed/AGENTS.md");
    assert!(global.is_managed_memory_path(&managed.to_string_lossy()));
    let traversal = home
        .join(".cac/managed/rules/../../managed/AGENTS.md")
        .to_string_lossy()
        .into_owned();
    assert!(global.is_managed_memory_path(&traversal));
    let outside = home.join(".cac/AGENTS.md");
    assert!(!global.is_managed_memory_path(&outside.to_string_lossy()));
    assert!(MemoryGlobalApi::is_managed_memory_path(
        &global,
        &managed.to_string_lossy()
    ));
}

#[test]
fn rejects_absolute_paths_outside_global_roots() {
    let global_root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.md");
    write(&secret, "outside content");
    write(
        &global_root.path().join(".cac/AGENTS.md"),
        "user instructions\n",
    );
    let global = MemoryGlobal::new(config(global_root.path()));
    let error = global
        .get_global_memory(None, &secret.to_string_lossy())
        .unwrap_err();
    assert!(matches!(
        error,
        context_management_contracts::memory::MemoryError::PathForbidden(_)
    ));
    let sibling = global_root.path().join(".cac-other/AGENTS.md");
    write(&sibling, "sibling content");
    let error = global
        .get_global_memory(None, &sibling.to_string_lossy())
        .unwrap_err();
    assert!(matches!(
        error,
        context_management_contracts::memory::MemoryError::PathForbidden(_)
    ));
}
