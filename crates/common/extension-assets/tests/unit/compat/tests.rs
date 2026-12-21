use crate::*;
use serde_json::json;

/// UT for compatibility switches defaulting closed and replacing their snapshot.
#[test]
fn ut_compatibility_flags_default_to_false() {
    let flags = CompatFlags::default();
    for kind in [CompatKind::OpenCode, CompatKind::Claude, CompatKind::Agents] {
        assert!(!flags.enabled(kind));
    }
    flags.apply(&json!({"opencodeCompat": true, "agentsCompat": true}));
    assert!(flags.enabled(CompatKind::OpenCode));
    assert!(!flags.enabled(CompatKind::Claude));
    assert!(flags.enabled(CompatKind::Agents));
}

/// UT for complete OpenCode and legacy tool-name mappings.
#[test]
fn ut_maps_opencode_and_legacy_tool_names() {
    for (source, expected) in [
        ("bash", "Bash"),
        ("write", "Write"),
        ("read", "Read"),
        ("edit", "Edit"),
        ("grep", "Grep"),
        ("glob", "Glob"),
        ("todowrite", "TodoWrite"),
        ("question", "AskUserQuestion"),
        ("task", "Agent"),
        ("skill", "Skill"),
        ("lsp", "LSP"),
        ("websearch", "WebSearch"),
        ("webfetch", "WebFetch"),
        ("plan_exit", "ExitPlanMode"),
        ("plan_enter", "EnterPlanMode"),
    ] {
        assert_eq!(map_tool_name(source), expected, "{source}");
    }
    for (source, expected) in [
        ("Task", "Agent"),
        ("KillShell", "TaskStop"),
        ("AgentOutputTool", "TaskOutput"),
        ("BashOutputTool", "TaskOutput"),
        ("dotfile", "Dotfile"),
        ("external_directory_read", "External_directory_read"),
        ("external_directory_write", "External_directory_write"),
    ] {
        assert_eq!(normalize_legacy_tool_name(source), expected, "{source}");
    }
    assert_eq!(map_tool_name("custom"), "custom");
}

/// UT for the non-MCP case-insensitive permission fallback.
#[test]
fn ut_permission_match_is_case_insensitive_except_mcp_compound_names() {
    assert!(tool_names_equal("bash", "Bash"));
    assert!(!tool_names_equal("mcp__Docs__search", "mcp__docs__search"));
}

/// UT for string, array and object tool declarations.
#[test]
fn ut_parses_tool_declarations_without_splitting_parenthesized_arguments() {
    assert_eq!(
        parse_tool_list(&json!("Bash(git log:*) Read")),
        ["Bash(git log:*)", "Read"]
    );
    assert_eq!(
        parse_tool_list(&json!({"bash": true, "write": false})),
        ["bash"]
    );
    assert_eq!(parse_tool_list(&json!({"bash": false})), ["*"]);
    assert_eq!(parse_tool_list(&json!({})), ["*"]);
    assert_eq!(
        parse_tool_list(&json!({"bash": null, "write": "inherit"})),
        ["bash", "write"]
    );
}

/// UT for JSONC comments outside string literals.
#[test]
fn ut_strips_json_comments_but_not_string_content() {
    let value = parse_jsonc(
        r#"{
      // comment
      "url": "https://example.test/*not a comment*/"
    }"#,
    )
    .unwrap();
    assert_eq!(value["url"], "https://example.test/*not a comment*/");
    assert!(parse_jsonc(r#"{"value": 1/* comment */2}"#).is_err());
}

/// UT for placeholder, transport, effort and color conversion boundaries.
#[test]
fn ut_converts_one_based_placeholders_and_maps_values() {
    assert_eq!(convert_argument_indices("$1 $2x $3."), "$0 $2x $2.");
    assert_eq!(infer_remote_type("https://example.test/sse"), "sse");
    assert_eq!(infer_remote_type("https://example.test/ssefoo"), "http");
    assert_eq!(infer_remote_type("https://example.test/SSE?x=1"), "sse");
    assert_eq!(infer_remote_type("wss://example.test"), "ws");
    assert_eq!(map_effort("thinking"), Some("high"));
    assert_eq!(map_color("primary"), "blue");
    assert_eq!(map_color("#ef4444"), "red");
    assert_eq!(map_color("#06b6d4"), "cyan");
    for (variant, expected) in [
        ("low", Some("low")),
        ("medium", Some("medium")),
        ("high", Some("high")),
        ("max", Some("max")),
        ("xhigh", Some("xhigh")),
        ("minimal", Some("low")),
        ("none", Some("low")),
        ("thinking", Some("high")),
        ("unknown", None),
    ] {
        assert_eq!(map_effort(variant), expected, "{variant}");
    }
    for (color, expected) in [
        ("#ef4444", "red"),
        ("#3b82f6", "blue"),
        ("#22c55e", "green"),
        ("#eab308", "yellow"),
        ("#a855f7", "purple"),
        ("#f97316", "orange"),
        ("#ec4899", "pink"),
        ("#06b6d4", "cyan"),
    ] {
        assert_eq!(map_color(color), expected, "{color}");
    }
}

/// UT for nearest-first OpenCode aliases without leaking aliases to Claude.
#[test]
fn ut_discovers_nearest_open_code_alias() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    let nested = root.join("src").join("nested");
    std::fs::create_dir_all(nested.join(".opencode").join("skills")).unwrap();
    std::fs::create_dir_all(nested.join(".opencode").join("skill")).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let dirs = discover_compat_dirs(&nested, None, ".opencode", "skills");
    assert_eq!(dirs.len(), 2);
    assert!(same_path(
        &dirs[0],
        &nested.join(".opencode").join("skills")
    ));
    assert!(same_path(&dirs[1], &nested.join(".opencode").join("skill")));

    std::fs::create_dir_all(nested.join(".claude").join("skill")).unwrap();
    assert!(discover_compat_dirs(&nested, None, ".claude", "skills").is_empty());
}

/// UT for lifting an inner Git boundary to the session project root and for no-Git fallback.
#[test]
fn ut_bounds_upward_discovery_by_the_effective_session_root() {
    let temp = tempfile::tempdir().unwrap();
    let outer = temp.path().join("outer");
    let inner = outer.join("packages/inner");
    let cwd = inner.join("src/deep");
    std::fs::create_dir_all(outer.join(".git")).unwrap();
    std::fs::create_dir_all(inner.join(".git")).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();

    let lifted = upward_directories(&cwd, Some(&outer));
    assert!(lifted.iter().any(|path| same_path(path, &inner)));
    assert!(same_path(lifted.last().unwrap(), &outer));

    let plain = temp.path().join("plain/a/b");
    std::fs::create_dir_all(&plain).unwrap();
    let no_git = upward_directories(&plain, None);
    assert!(same_path(&no_git[0], &plain));
    assert!(same_path(&no_git[1], plain.parent().unwrap()));
}

/// UT for canonical project-file placement at the nearest Git worktree root.
#[test]
fn ut_resolves_the_git_root_or_keeps_a_plain_directory() {
    let temp = tempfile::tempdir().unwrap();
    let repository = temp.path().join("repo");
    let nested = repository.join("src/deep");
    std::fs::create_dir_all(repository.join(".git")).unwrap();
    std::fs::create_dir_all(&nested).unwrap();
    assert!(same_path(&canonical_git_root_or_self(&nested), &repository));

    let plain = temp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert!(same_path(&canonical_git_root_or_self(&plain), &plain));
}

/// UT for OpenCode configuration file precedence within project directories.
#[test]
fn ut_discovers_opencode_configuration_files_in_precedence_order() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    let nested = root.join("nested");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(nested.join(".opencode")).unwrap();
    std::fs::write(nested.join("opencode.jsonc"), "{}").unwrap();
    std::fs::write(nested.join(".opencode/config.json"), "{}").unwrap();
    std::fs::write(root.join("opencode.json"), "{}").unwrap();

    let files = discover_opencode_config_files(&nested, None, None);
    let project: Vec<_> = files
        .into_iter()
        .filter_map(|(path, user)| (!user).then_some(path))
        .collect();
    assert_eq!(project.len(), 3);
    assert!(same_path(&project[0], &nested.join("opencode.jsonc")));
    assert!(same_path(
        &project[1],
        &nested.join(".opencode/config.json")
    ));
    assert!(same_path(&project[2], &root.join("opencode.json")));
}

/// UT for the explicit OpenCode user root supplied by the owning plugin's
/// environment service.
#[test]
fn ut_explicit_opencode_root_replaces_default_user_candidates() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("repo");
    let user = temp.path().join("custom-opencode");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::create_dir_all(user.join("skills")).unwrap();
    std::fs::write(user.join("opencode.json"), "{}").unwrap();

    assert_eq!(
        discover_user_compat_dirs(CompatKind::OpenCode, "skills", Some(&user)),
        [user.join("skills")]
    );
    let user_files: Vec<_> = discover_opencode_config_files(&project, None, Some(&user))
        .into_iter()
        .filter_map(|(path, is_user)| is_user.then_some(path))
        .collect();
    assert_eq!(user_files, [user.join("opencode.json")]);
}

/// UT for suppressing an additional asset root that resolves to the primary root.
#[test]
fn ut_additional_asset_root_is_distinct_after_resolution() {
    let temp = tempfile::tempdir().unwrap();
    let primary = temp.path().join("config");
    let separate = temp.path().join("additional");
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::create_dir_all(&separate).unwrap();

    assert_eq!(distinct_additional_assets_dir(&primary, &primary), None);
    assert_eq!(
        distinct_additional_assets_dir(&separate, &primary),
        Some(separate)
    );
}

/// UT for linked worktree fallback without depending on an installed Git executable.
#[test]
fn ut_linked_worktree_uses_main_only_when_native_kind_is_missing() {
    let temp = tempfile::tempdir().unwrap();
    let main = temp.path().join("main");
    let git_dir = main.join(".git/worktrees/linked");
    let linked = temp.path().join("linked");
    let cwd = linked.join("src");
    let inherited = main.join(".cac/agents");
    std::fs::create_dir_all(&inherited).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::write(
        linked.join(".git"),
        "gitdir: ../main/.git/worktrees/linked\n",
    )
    .unwrap();
    std::fs::write(git_dir.join("commondir"), "../..\n").unwrap();
    std::fs::write(git_dir.join("gitdir"), "../../../../linked/.git\n").unwrap();
    assert!(same_path(&canonical_git_root_or_self(&cwd), &main));

    let unrelated = temp.path().join("unrelated");
    std::fs::create_dir_all(&unrelated).unwrap();
    std::fs::copy(linked.join(".git"), unrelated.join(".git")).unwrap();
    assert!(same_path(
        &canonical_git_root_or_self(&unrelated),
        &unrelated
    ));
    assert!(discover_native_project_dirs(&unrelated, None, "agents").is_empty());

    let found = discover_native_project_dirs(&cwd, Some(&main), "agents");
    assert_eq!(found.len(), 1);
    assert!(same_path(&found[0], &inherited));
    let local = linked.join(".cac/agents");
    std::fs::create_dir_all(&local).unwrap();
    let found = discover_native_project_dirs(&cwd, Some(&main), "agents");
    assert_eq!(found.len(), 1);
    assert!(same_path(&found[0], &local));
}
