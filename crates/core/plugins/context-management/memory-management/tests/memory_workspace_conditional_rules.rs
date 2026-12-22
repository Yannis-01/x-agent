//! SDV for optional conditional rule injection through the workspace service.
use std::{fs, sync::Arc};

use codeagent_plugin_memory_management::memory_rules::{MemoryRules, MemoryRulesConfig};
use codeagent_plugin_memory_management::memory_workspace::{
    ATTACHMENT_CONDITIONAL_RULES, MemoryWorkspace, MemoryWorkspaceConfig,
};
use context_management_contracts::SessionId;
use context_management_contracts::memory::MemoryRulesService;

fn fixture() -> (tempfile::TempDir, tempfile::TempDir) {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let rules = project.path().join(".cac/rules");
    fs::create_dir_all(&rules).unwrap();
    fs::write(
        rules.join("rust.md"),
        "---\ntype: feedback\nlayer: dynamic\ndescription: Rust rule\npaths: [\"src/**/*.rs\"]\n---\nUse rustfmt\n",
    )
    .unwrap();
    fs::write(
        rules.join("persistent.md"),
        "---\ntype: feedback\ndescription: Persistent rule\npaths: [\"src/**/*.rs\"]\n---\nPersistent rule body\n",
    )
    .unwrap();
    (project, home)
}

fn workspace(project: &std::path::Path, home: &std::path::Path) -> MemoryWorkspace {
    let rules = MemoryRules::new(MemoryRulesConfig {
        home_dir: Some(home.to_path_buf()),
        user_settings_enabled: true,
    });
    let config = MemoryWorkspaceConfig {
        home_dir: Some(home.to_path_buf()),
        ..MemoryWorkspaceConfig::default()
    };
    let _ = project;
    MemoryWorkspace::new(config)
        .with_rules_service(Arc::new(MemoryRulesService::new(Box::new(rules))))
}

#[test]
fn injects_matching_rule_once_and_resets_on_session_close() {
    let (project, home) = fixture();
    let workspace = workspace(project.path(), home.path());
    let session = SessionId::from("session-rules");
    let directory = project.path().to_string_lossy().into_owned();
    let paths = vec!["src/a/b.rs".to_string()];
    let attachments = workspace.conditional_rule_attachments(&session, &directory, &paths);
    assert_eq!(attachments.len(), 1_usize);
    assert_eq!(attachments[0].subtype, ATTACHMENT_CONDITIONAL_RULES);
    assert_eq!(attachments[0].content.as_str(), Some("Use rustfmt"));

    let again = workspace.conditional_rule_attachments(&session, &directory, &paths);
    assert!(again.is_empty());
    workspace.reset_session(&session);
    let after_reset = workspace.conditional_rule_attachments(&session, &directory, &paths);
    assert_eq!(after_reset.len(), 1_usize);

    let unmatched = workspace.conditional_rule_attachments(
        &SessionId::from("other"),
        &directory,
        &["docs/readme.md".to_string()],
    );
    assert!(unmatched.is_empty());
}
