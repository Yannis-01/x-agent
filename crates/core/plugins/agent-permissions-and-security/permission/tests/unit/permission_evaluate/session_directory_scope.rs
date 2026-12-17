use super::*;

fn rule(tool: &str, pattern: &str, behavior: DecisionVote) -> RuleSpec {
    RuleSpec {
        id: format!("{tool}({pattern})"),
        matcher_id: crate::permission_rules::parse_permission_rules::FILE_PATH_MATCHER_ID.into(),
        behavior,
        parameters: serde_json::json!({ "tool": tool, "pattern": pattern }),
        source: Default::default(),
    }
}

fn path(text: &str) -> PathBuf {
    PathBuf::from(text)
}

#[test]
fn write_and_edit_rules_grant_read_write_and_read_rules_grant_read_only() {
    let rules = [
        rule("Edit", "/repo/src", DecisionVote::Allow),
        rule("Write", "/repo/docs", DecisionVote::Allow),
        rule("Read", "/repo/notes", DecisionVote::Allow),
    ];
    let directories = directories_from_allow_rules(&rules, Path::new("/work"));
    assert_eq!(
        directories.read_write,
        vec![path("/repo/docs"), path("/repo/src")]
    );
    assert_eq!(directories.read_only, vec![path("/repo/notes")]);
}

#[test]
fn wildcards_and_relative_paths_resolve_to_directories() {
    let rules = [
        rule("Edit", "src/**", DecisionVote::Allow),
        rule("Edit", "src/ma*", DecisionVote::Allow),
        rule("Read", "*.log", DecisionVote::Allow),
    ];
    let directories = directories_from_allow_rules(&rules, Path::new("/work"));
    assert_eq!(directories.read_write, vec![path("/work/src")]);
    assert_eq!(directories.read_only, vec![path("/work")]);
}

#[test]
fn deny_rules_and_rules_without_a_directory_are_ignored() {
    let rules = [
        rule("Edit", "/repo", DecisionVote::Deny),
        rule("Edit", "/repo", DecisionVote::Ask),
        // 其他工具的路径规则不进入沙箱目录。
        rule("Glob", "/repo", DecisionVote::Allow),
        RuleSpec {
            id: "read".into(),
            matcher_id: crate::permission_rules::parse_permission_rules::TOOL_NAME_MATCHER_ID
                .into(),
            behavior: DecisionVote::Allow,
            parameters: serde_json::json!({ "name": "Read" }),
            source: Default::default(),
        },
    ];
    let directories = directories_from_allow_rules(&rules, Path::new("/work"));
    assert!(directories.read_write.is_empty());
    assert!(directories.read_only.is_empty());
}
