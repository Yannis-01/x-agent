//! SDV for memory-rules discovery, glob matching and metadata preservation.
use std::{fs, path::Path};

use codeagent_plugin_memory_management::memory_rules::{
    MemoryRules, MemoryRulesConfig, match_glob, merge_preserving_metadata,
};
use context_management_contracts::memory::{MemoryError, MemoryLayer};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn project_fixture() -> (tempfile::TempDir, tempfile::TempDir) {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    write(
        &project.path().join(".cac/rules/rust.md"),
        "---\ntype: project\ndescription: Rust rule\npaths: [\"src/**/*.rs\"]\n---\nUse rustfmt\n",
    );
    write(
        &project.path().join(".cac/rules/unconditional.md"),
        "---\ntype: feedback\ndescription: Always\n---\nAlways apply\n",
    );
    write(
        &home.path().join(".cac/rules/user.md"),
        "---\ntype: user\ndescription: User rule\n---\nUser rule body\n",
    );
    (project, home)
}

fn rules_config(home: &Path) -> MemoryRulesConfig {
    MemoryRulesConfig {
        home_dir: Some(home.to_path_buf()),
        user_settings_enabled: true,
    }
}

#[test]
fn discovers_project_and_user_rules_with_frontmatter() {
    let (project, home) = project_fixture();
    let rules = MemoryRules::new(rules_config(home.path()));
    let list = rules
        .list_rule_memories(&project.path().to_string_lossy())
        .unwrap();
    assert_eq!(list.len(), 3_usize);
    let rust = list
        .iter()
        .find(|file| file.path.ends_with("rust.md"))
        .unwrap();
    assert_eq!(
        rust.globs.as_deref(),
        Some(&["src/**/*.rs".to_string()][..])
    );
    assert_eq!(rust.content, "Use rustfmt");
    assert_eq!(
        rust.r#type,
        context_management_contracts::memory::MemoryType::Project
    );
}

#[test]
fn matches_conditional_rules_and_path_traversal_is_forbidden() {
    let (project, home) = project_fixture();
    let rules = MemoryRules::new(rules_config(home.path()));
    let dir = project.path().to_string_lossy().into_owned();
    let hits = rules
        .match_conditional_rules(&dir, &["src/a/b.rs".to_string()])
        .unwrap();
    assert_eq!(hits.len(), 1_usize);
    assert!(hits[0].path.ends_with("rust.md"));
    let absolute = project
        .path()
        .join("src/a/b.rs")
        .to_string_lossy()
        .into_owned();
    let hits = rules.match_conditional_rules(&dir, &[absolute]).unwrap();
    assert_eq!(hits.len(), 1_usize);
    assert!(
        rules
            .match_conditional_rules(&dir, &["docs/a.md".to_string()])
            .unwrap()
            .is_empty()
    );

    let error = rules.get_rule_memory(&dir, "../secret.md").unwrap_err();
    assert!(matches!(error, MemoryError::PathForbidden(_)));
    let outside = home.path().join("outside.md");
    write(&outside, "secret");
    let error = rules
        .get_rule_memory(&dir, &outside.to_string_lossy())
        .unwrap_err();
    assert!(matches!(error, MemoryError::PathForbidden(_)));
}

#[test]
fn effective_layer_falls_back_by_type_and_explicit_layer_wins() {
    let (project, home) = project_fixture();
    write(
        &project.path().join(".cac/rules/explicit.md"),
        "---\ntype: feedback\nlayer: dynamic\n---\nDynamic body\n",
    );
    let rules = MemoryRules::new(rules_config(home.path()));
    let dir = project.path().to_string_lossy().into_owned();
    let _ = rules.list_rule_memories(&dir).unwrap();
    assert_eq!(
        rules.effective_rule_layer(&dir, "unconditional.md"),
        Some(MemoryLayer::Persistent)
    );
    assert_eq!(
        rules.effective_rule_layer(&dir, "rust.md"),
        Some(MemoryLayer::Dynamic)
    );
    assert_eq!(
        rules.effective_rule_layer(&dir, "explicit.md"),
        Some(MemoryLayer::Dynamic)
    );
    let _ = home;
}

#[test]
fn conditional_rule_matching_excludes_persistent_rules() {
    let (project, home) = project_fixture();
    write(
        &project.path().join(".cac/rules/persistent-explicit.md"),
        "---\ntype: project\nlayer: persistent\ndescription: Persistent explicit\npaths: [\"src/**\"]\n---\nPersistent explicit body\n",
    );
    write(
        &project.path().join(".cac/rules/persistent-feedback.md"),
        "---\ntype: feedback\ndescription: Persistent feedback fallback\npaths: [\"src/**\"]\n---\nPersistent feedback body\n",
    );
    let rules = MemoryRules::new(rules_config(home.path()));
    let dir = project.path().to_string_lossy().into_owned();
    let hits = rules
        .match_conditional_rules(&dir, &["src/a/b.rs".to_string()])
        .unwrap();
    assert_eq!(hits.len(), 1_usize);
    assert!(hits[0].path.ends_with("rust.md"));
}

#[test]
fn glob_matching_supports_doublestar_braces_and_classes() {
    assert!(match_glob("src/**/*.rs", "src/a/b.rs"));
    assert!(match_glob("src/**/*.rs", "src/a.rs"));
    assert!(!match_glob("*.md", "src/a.md"));
    assert!(match_glob("**/*.md", "src/a.md"));
    assert!(match_glob("{a,b}.ts", "a.ts"));
    assert!(match_glob("{a,b}.ts", "b.ts"));
    assert!(!match_glob("{a,b}.ts", "c.ts"));
    assert!(match_glob("file?.txt", "file1.txt"));
    assert!(match_glob("[ab].txt", "a.txt"));
    assert!(!match_glob("[ab].txt", "c.txt"));
    assert!(match_glob("src\\a\\b.rs", "src/a/b.rs"));
}

#[test]
fn merge_preserving_metadata_keeps_type_and_layer() {
    let existing = "---\ntype: feedback\nlayer: dynamic\ndescription: old\n---\nold body\n";
    let incoming = "---\ntype: project\nlayer: persistent\ndescription: new\n---\nnew body\n";
    let merged = merge_preserving_metadata(existing, incoming).unwrap();
    assert!(merged.contains("type: feedback"));
    assert!(merged.contains("layer: dynamic"));
    assert!(merged.contains("new body"));
    assert!(merged.contains("description: new"));
}
