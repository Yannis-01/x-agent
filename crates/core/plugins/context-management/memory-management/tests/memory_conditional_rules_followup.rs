//! Follow-up regression tests for conditional rule discovery from CRLF fixtures
//! and from user-message paths in the real turn lifecycle.

use std::{fs, path::Path, sync::Arc};

use codeagent_plugin_memory_management::memory_rules::{
    MemoryRules, MemoryRulesConfig, parse_frontmatter, processed_content,
};
use codeagent_plugin_memory_management::memory_workspace::{
    ATTACHMENT_CONDITIONAL_RULES, MemoryWorkspace, MemoryWorkspaceConfig,
};
use context_management_contracts::SessionId;
use context_management_contracts::memory::{MemoryFrontmatterType, MemoryRulesService};
use context_management_contracts::session::{ConversationMessageExt, Message, MessageBlock};
use core_contracts::ToolCallId;

const BODY_MARKER: &str = "CONDITIONAL_RULE_BODY_MARKER_7f3a";

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn crlf_rule() -> String {
    format!(
        "---\r\ntype: project\r\ndescription: Conditional rule\r\npaths: [\"src/**\"]\r\n---\r\n{BODY_MARKER}\r\n"
    )
}

fn fixture() -> (tempfile::TempDir, tempfile::TempDir) {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    write(
        &project.path().join(".cac/rules/conditional-rule.md"),
        &crlf_rule(),
    );
    (project, home)
}

fn workspace(home: &Path) -> MemoryWorkspace {
    let rules = MemoryRules::new(MemoryRulesConfig {
        home_dir: Some(home.to_path_buf()),
        user_settings_enabled: true,
    });
    let config = MemoryWorkspaceConfig {
        home_dir: Some(home.to_path_buf()),
        ..MemoryWorkspaceConfig::default()
    };
    MemoryWorkspace::new(config)
        .with_rules_service(Arc::new(MemoryRulesService::new(Box::new(rules))))
}

fn user_message(text: &str) -> Message {
    Message::User(ConversationMessageExt::new(vec![MessageBlock::Text {
        text: text.to_owned(),
    }]))
}

#[test]
fn parses_and_strips_frontmatter_for_crlf_and_lf() {
    for ending in ["\r\n", "\n"] {
        let text = format!(
            "---{ending}type: project{ending}description: Desc{ending}paths: [\"src/**\"]{ending}---{ending}{BODY_MARKER}{ending}"
        );
        let parsed = parse_frontmatter(&text).expect("frontmatter parses");
        assert_eq!(parsed.kind, Some(MemoryFrontmatterType::Project));
        assert_eq!(parsed.description, "Desc");
        assert_eq!(parsed.globs, Some(vec!["src/**".to_owned()]));
        assert_eq!(processed_content(&text), BODY_MARKER);
    }
}

#[test]
fn matches_conditional_rule_from_crlf_project_fixture() {
    let (project, home) = fixture();
    let rules = MemoryRules::new(MemoryRulesConfig {
        home_dir: Some(home.path().to_path_buf()),
        user_settings_enabled: true,
    });
    let directory = project.path().to_string_lossy().into_owned();
    let hits = rules
        .match_conditional_rules(&directory, &["src/main.rs".to_owned()])
        .unwrap();
    assert_eq!(hits.len(), 1_usize);
    assert!(hits[0].path.ends_with("conditional-rule.md"));
    assert_eq!(hits[0].content, BODY_MARKER);
    assert!(
        rules
            .match_conditional_rules(&directory, &["docs/readme.md".to_owned()])
            .unwrap()
            .is_empty()
    );
    let file = rules
        .get_rule_memory(&directory, "conditional-rule.md")
        .unwrap();
    assert_eq!(file.content, BODY_MARKER);
}

#[test]
fn invalid_frontmatter_rule_is_skipped_without_hiding_valid_rules() {
    let (project, home) = fixture();
    write(
        &project.path().join(".cac/rules/broken.md"),
        "---\ntype: [broken\n---\nbroken body\n",
    );
    let rules = MemoryRules::new(MemoryRulesConfig {
        home_dir: Some(home.path().to_path_buf()),
        user_settings_enabled: true,
    });
    let directory = project.path().to_string_lossy().into_owned();
    let hits = rules
        .match_conditional_rules(&directory, &["src/main.rs".to_owned()])
        .unwrap();
    assert_eq!(hits.len(), 1_usize);
    assert!(hits[0].path.ends_with("conditional-rule.md"));
}

#[test]
fn collects_conditional_rules_from_user_prompt_and_read_paths() {
    let (project, home) = fixture();
    let workspace = workspace(home.path());
    let directory = project.path().to_string_lossy().into_owned();

    let prompt_session = SessionId::from("session-user-prompt");
    let prompt_messages = vec![user_message("请读取 `src/main.rs` 并总结")];
    let attachments = workspace.collect_conditional_rule_attachments(
        &prompt_session,
        &directory,
        "",
        &prompt_messages,
    );
    assert_eq!(attachments.len(), 1_usize);
    assert_eq!(attachments[0].subtype, ATTACHMENT_CONDITIONAL_RULES);
    assert_eq!(attachments[0].content.as_str(), Some(BODY_MARKER));
    assert!(
        workspace
            .collect_conditional_rule_attachments(&prompt_session, &directory, "", &prompt_messages)
            .is_empty()
    );
    workspace.reset_session(&prompt_session);
    assert_eq!(
        workspace
            .collect_conditional_rule_attachments(&prompt_session, &directory, "", &prompt_messages)
            .len(),
        1_usize
    );

    let embedded_session = SessionId::from("session-embedded-prompt");
    let embedded_messages = vec![user_message("请检查src/main.rs的实现")];
    let embedded = workspace.collect_conditional_rule_attachments(
        &embedded_session,
        &directory,
        "",
        &embedded_messages,
    );
    assert_eq!(embedded.len(), 1_usize);

    let tool_session = SessionId::from("session-read-tool");
    let tool_messages = vec![Message::Assistant(ConversationMessageExt::new(vec![
        MessageBlock::ToolUse {
            id: ToolCallId::from("call-1"),
            name: "Read".to_owned(),
            input: serde_json::json!({ "file_path": "src/main.rs" }),
        },
    ]))];
    let tool_attachments = workspace.collect_conditional_rule_attachments(
        &tool_session,
        &directory,
        "",
        &tool_messages,
    );
    assert_eq!(tool_attachments.len(), 1_usize);
    assert_eq!(tool_attachments[0].content.as_str(), Some(BODY_MARKER));

    let query_session = SessionId::from("session-query-path");
    let no_path_messages = vec![user_message("帮我看一下")];
    let query_attachments = workspace.collect_conditional_rule_attachments(
        &query_session,
        &directory,
        "请读取 src/main.rs",
        &no_path_messages,
    );
    assert_eq!(query_attachments.len(), 1_usize);
}
