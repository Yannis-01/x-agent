//! SDV for ContextFS to legacy memory migration.
use std::{fs, path::Path};

use codeagent_plugin_memory_management::memory_migration::{
    MemoryMigration, MemoryMigrationConfig,
};
use context_management_contracts::memory::MemoryMigrationApi;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn meta_json(title: &str, state: &str, aliases: &[&str]) -> String {
    let aliases = aliases
        .iter()
        .map(|alias| format!("\"{alias}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(r#"{{"title": "{title}", "state": "{state}", "aliases": [{aliases}]}}"#)
}

fn fixture(memory_dir: &Path) {
    let memories = memory_dir.join("contextfs/memories");
    write(
        &memories.join("profile/a/.meta.json"),
        &meta_json("Profile A", "active", &["Alias A"]),
    );
    write(&memories.join("profile/a/content.md"), "Body A\n");
    write(
        &memories.join("preferences/b/.meta.json"),
        &meta_json("Pref B", "active", &[]),
    );
    write(
        &memories.join("preferences/b/content.md"),
        "# Heading\nSecond line\n",
    );
    write(
        &memories.join("entities/c/.meta.json"),
        &meta_json("Entity C", "active", &[]),
    );
    write(&memories.join("entities/c/content.md"), "entity body\n");
    write(
        &memories.join("experiences/e/.meta.json"),
        &meta_json("Exp E", "active", &["Alias E"]),
    );
    write(
        &memories.join("experiences/e/content.md"),
        "experience body\n",
    );
    write(
        &memories.join("tools/t/.meta.json"),
        &meta_json("Tool T", "active", &[]),
    );
    write(&memories.join("tools/t/content.md"), "tool body\n");
    write(
        &memories.join("skills/s/.meta.json"),
        &meta_json("Skill S", "active", &[]),
    );
    write(&memories.join("skills/s/content.md"), "skill body\n");
    write(
        &memories.join("unknown/x/.meta.json"),
        &meta_json("Unknown X", "active", &[]),
    );
    write(&memories.join("unknown/x/content.md"), "unknown body\n");
    write(
        &memories.join("profile/inactive/.meta.json"),
        &meta_json("Inactive", "archived", &[]),
    );
    write(&memories.join("profile/inactive/content.md"), "old body\n");
    write(
        &memories.join("experiences/bad/.meta.json"),
        &meta_json("Bad", "active", &[]),
    );
}

fn name_list(report: &context_management_contracts::memory::MigrationReport) -> Vec<String> {
    report
        .mappings
        .iter()
        .map(|mapping| mapping.legacy_type.clone())
        .collect()
}

#[test]
fn migrates_types_descriptions_index_and_marker_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fixture(root);
    write(&root.join("MEMORY.md"), "- [Old](a.md)\n");
    let migration = MemoryMigration::new(MemoryMigrationConfig);
    let memory_dir = root.to_string_lossy().into_owned();
    let report = migration
        .migrate_contextfs_to_legacy(&memory_dir, false)
        .unwrap();
    assert_eq!(report.migrated_count, 6_u32);
    assert_eq!(report.skipped_count, 2_u32);
    assert_eq!(report.errors.len(), 1_usize);
    assert!(report.errors[0].error.chars().count() <= 200_usize);
    let types = name_list(&report);
    assert!(types.contains(&"user".to_string()));
    assert!(types.contains(&"feedback".to_string()));
    assert!(types.contains(&"project".to_string()));
    assert!(types.contains(&"experience".to_string()));
    assert_eq!(
        types.iter().filter(|value| *value == "reference").count(),
        2_usize
    );

    let a = fs::read_to_string(root.join("a.md")).unwrap();
    assert!(a.contains("type: user"));
    assert!(a.contains("description: Alias A"));
    assert!(a.contains("Body A"));
    let b = fs::read_to_string(root.join("b.md")).unwrap();
    assert!(b.contains("type: feedback"));
    assert!(b.contains("description: Heading"));
    let c = fs::read_to_string(root.join("c.md")).unwrap();
    assert!(c.contains("type: project"));
    assert!(c.contains("description: entity body"));

    let index = fs::read_to_string(root.join("MEMORY.md")).unwrap();
    assert_eq!(index.matches("(a.md)").count(), 1_usize);
    assert!(index.contains("(b.md)"));
    assert!(index.contains("(c.md)"));
    assert!(root.join("contextfs/memories/.migrated-to-legacy").exists());
    assert!(
        root.join("contextfs/memories/profile/a/content.md")
            .exists()
    );

    let second = migration
        .migrate_contextfs_to_legacy(&memory_dir, false)
        .unwrap();
    assert_eq!(second.migrated_count, 0_u32);
    assert!(second.mappings.is_empty());
    assert_eq!(fs::read_to_string(root.join("MEMORY.md")).unwrap(), index);
    assert!(migration.is_migrated(&memory_dir));
}

#[test]
fn dry_run_previews_without_disk_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fixture(root);
    let migration = MemoryMigration::new(MemoryMigrationConfig);
    let memory_dir = root.to_string_lossy().into_owned();
    let report = migration.dry_run_contextfs_to_legacy(&memory_dir).unwrap();
    assert_eq!(report.migrated_count, 6_u32);
    assert!(!root.join("a.md").exists());
    assert!(!root.join("b.md").exists());
    assert!(!root.join("MEMORY.md").exists());
    assert!(!root.join("contextfs/memories/.migrated-to-legacy").exists());
    assert!(!migration.is_migrated(&memory_dir));
}

#[test]
fn missing_contextfs_returns_empty_report() {
    let dir = tempfile::tempdir().unwrap();
    let migration = MemoryMigration::new(MemoryMigrationConfig);
    let report = migration
        .migrate_contextfs_to_legacy(&dir.path().to_string_lossy(), false)
        .unwrap();
    assert_eq!(report.migrated_count, 0_u32);
    assert!(report.errors.is_empty());
    assert!(!migration.is_migrated(&dir.path().to_string_lossy()));
}
