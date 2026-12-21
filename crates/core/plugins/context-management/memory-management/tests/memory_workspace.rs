//! SDV for workspace discovery, scanning, prompt assembly, gates and path detection.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsStore};
use codeagent_plugin_memory_management::memory_workspace::{
    MAX_ENTRYPOINT_BYTES, MAX_ENTRYPOINT_LINES, MemorySettings, MemoryWorkspace,
    MemoryWorkspaceConfig, build_memory_prompt, can_use_tool, is_auto_managed_memory_pattern,
    is_auto_mem_path, is_deletable_memory_path, is_memory_directory, is_memory_file,
    is_shell_command_targeting_memory, scan_memory_files_with_status, truncate_entrypoint_content,
    validate_memory_index,
};
use context_management_contracts::memory::{
    MemoryStatsService, MemoryToolDecision, MemoryType, ScanOptions,
};
use tempfile::TempDir;

struct Fixture {
    root: TempDir,
    home: PathBuf,
    memory_base: PathBuf,
    managed: PathBuf,
    project: PathBuf,
    auto_mem: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let memory_base = root.path().join("memory-base");
        let managed = memory_base.join("managed");
        let project = root.path().join("project");
        let auto_mem = root.path().join("auto-memory");
        for directory in [&home, &memory_base, &managed, &project, &auto_mem] {
            fs::create_dir_all(directory).unwrap();
        }
        Self {
            root,
            home,
            memory_base,
            managed,
            project,
            auto_mem,
        }
    }

    fn config(&self) -> MemoryWorkspaceConfig {
        MemoryWorkspaceConfig {
            home_dir: Some(self.home.clone()),
            memory_base: Some(self.memory_base.clone()),
            remote_memory_base: false,
            auto_memory_dir: Some(self.auto_mem.clone()),
            managed_dir: Some(self.managed.clone()),
            additional_directories: Vec::new(),
            additional_assets_dir: None,
            include_external: false,
            settings: MemorySettings::default(),
        }
    }
}

fn write_md(path: &Path, frontmatter: &str, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, format!("---\n{frontmatter}\n---\n{body}\n")).unwrap();
}

/// SDV for MEMORY.md double-layer truncation.
/// # Brief
/// Line limit truncates before byte limit; byte limit cuts at the last newline.
#[test]
fn sdv_truncate_entrypoint_lines_bytes_and_flags() {
    let short = "line 1\nline 2\n";
    let result = truncate_entrypoint_content(short);
    assert!(!result.was_line_truncated);
    assert!(!result.was_byte_truncated);
    assert_eq!(result.content, short);

    let many: String = (0..(MAX_ENTRYPOINT_LINES + 5_usize))
        .map(|index| format!("line-{index}\n"))
        .collect();
    let result = truncate_entrypoint_content(&many);
    assert!(result.was_line_truncated);
    assert!(result.content.contains("line-0"));
    assert!(result.content.contains("line-199"));
    assert!(!result.content.contains("line-200"));
    assert!(result.content.to_ascii_lowercase().contains("warning"));

    let long_line = format!("{}\n", "x".repeat(400_usize));
    let long = long_line.repeat(100_usize);
    assert!(long.len() > MAX_ENTRYPOINT_BYTES);
    let result = truncate_entrypoint_content(&long);
    assert!(result.was_byte_truncated);
    assert_eq!(result.byte_count, result.content.len());
    assert!(result.content.to_ascii_lowercase().contains("warning"));
}

/// SDV for MEMORY.md dangling pointer validation.
/// # Brief
/// Removes dangling pointer lines while preserving valid, URL, and non-md lines;
/// all-valid input performs no write.
#[test]
fn sdv_validate_memory_index_removes_only_dangling_md_pointers() {
    let dir = tempfile::tempdir().unwrap();
    write_md(&dir.path().join("valid.md"), "type: user", "body");
    let index = dir.path().join("MEMORY.md");
    fs::write(
        &index,
        "- [Valid](valid.md) — ok\n- [Missing](missing.md) — dangling\n- [Web](https://example.com/x.md) — url\n- [Text](notes.txt) — not md\nplain line\n",
    )
    .unwrap();
    let removed = validate_memory_index(dir.path().to_str().unwrap()).unwrap();
    assert_eq!(removed, 1);
    let text = fs::read_to_string(&index).unwrap();
    assert!(text.contains("[Valid](valid.md)"));
    assert!(!text.contains("[Missing](missing.md)"));
    assert!(text.contains("https://example.com/x.md"));
    assert!(text.contains("notes.txt"));

    let before = fs::read_to_string(&index).unwrap();
    assert_eq!(
        validate_memory_index(dir.path().to_str().unwrap()).unwrap(),
        0
    );
    assert_eq!(fs::read_to_string(&index).unwrap(), before);
    assert_eq!(
        validate_memory_index(dir.path().join("missing-dir").to_str().unwrap()).unwrap(),
        0
    );
}

/// SDV for memory prompt assembly.
/// # Brief
/// Missing/empty entrypoint yields placeholder; existing entrypoint is wrapped in
/// MEMORY.md section and builder never creates the directory.
#[test]
fn sdv_build_memory_prompt_instructions_placeholder_and_entrypoint() {
    let dir = tempfile::tempdir().unwrap();
    let missing_dir = dir.path().join("not-created");
    let prompt = build_memory_prompt(missing_dir.to_str().unwrap(), "auto memory");
    assert!(prompt.contains("What NOT to save"));
    for kind in ["user", "feedback", "project", "reference", "experience"] {
        assert!(prompt.contains(kind), "missing type {kind}");
    }
    assert!(prompt.contains("currently empty"));
    assert!(!missing_dir.exists());

    fs::create_dir_all(&missing_dir).unwrap();
    fs::write(
        missing_dir.join("MEMORY.md"),
        "- [Title](topic.md) — hook\n",
    )
    .unwrap();
    let prompt = build_memory_prompt(missing_dir.to_str().unwrap(), "auto memory");
    assert!(prompt.contains("## MEMORY.md"));
    assert!(prompt.contains("- [Title](topic.md) — hook"));
}

/// SDV for auto-memory write gate and path traversal protection.
/// # Brief
/// Read/Grep/Glob and read-only Bash are allowed; Edit/Write only inside autoMem;
/// traversal outside autoMem is denied with the design message.
#[test]
fn sdv_write_gate_whitelist_and_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let auto = dir.path().join("auto-memory");
    fs::create_dir_all(&auto).unwrap();
    let inside = auto.join("topic.md");
    assert!(is_auto_mem_path(
        inside.to_str().unwrap(),
        auto.to_str().unwrap()
    ));
    assert!(!is_auto_mem_path(
        auto.join("..").join("escape.md").to_str().unwrap(),
        auto.to_str().unwrap()
    ));

    for tool in ["Read", "Grep", "Glob"] {
        assert_eq!(
            can_use_tool(tool, &serde_json::json!({}), auto.to_str().unwrap()),
            MemoryToolDecision::Allow
        );
    }
    assert_eq!(
        can_use_tool(
            "Write",
            &serde_json::json!({"file_path": inside}),
            auto.to_str().unwrap()
        ),
        MemoryToolDecision::Allow
    );
    let denied = can_use_tool(
        "Write",
        &serde_json::json!({"file_path": dir.path().join("outside.md")}),
        auto.to_str().unwrap(),
    );
    assert!(matches!(denied, MemoryToolDecision::Deny { .. }));
    if let MemoryToolDecision::Deny { message } = denied {
        assert_eq!(
            message,
            "only Read/Grep/Glob, read-only Bash, Edit/Write within autoMemDir are allowed"
        );
    }
    assert_eq!(
        can_use_tool(
            "Bash",
            &serde_json::json!({"command": "git status --short"}),
            auto.to_str().unwrap()
        ),
        MemoryToolDecision::Allow
    );
    assert!(matches!(
        can_use_tool(
            "Bash",
            &serde_json::json!({"command": "rm -rf /tmp/x"}),
            auto.to_str().unwrap()
        ),
        MemoryToolDecision::Deny { .. }
    ));
    assert!(matches!(
        can_use_tool(
            "UnknownTool",
            &serde_json::json!({}),
            auto.to_str().unwrap()
        ),
        MemoryToolDecision::Deny { .. }
    ));
    #[cfg(windows)]
    {
        let head = can_use_tool(
            "Bash",
            &serde_json::json!({"command": "head -n 5 file.txt"}),
            auto.to_str().unwrap(),
        );
        assert!(matches!(head, MemoryToolDecision::Deny { .. }));
        if let MemoryToolDecision::Deny { message } = head {
            assert!(message.contains("Read") && message.contains("offset"));
        }
    }
}

/// SDV for managed memory detection, shell pattern and directory predicates.
/// # Brief
/// Auto/agent/session/transcript paths are managed; AGENTS/rules are not; traversal
/// is normalized before matching.
#[test]
fn sdv_memory_file_detection_and_shell_targeting() {
    let dir = tempfile::tempdir().unwrap();
    let auto = dir.path().join("auto-memory").join("topic.md");
    let agent = dir.path().join(".cac/agent-memory/reviewer/a.md");
    let local_agent = dir.path().join(".cac/agent-memory-local/reviewer/a.md");
    let session = dir.path().join("session-memory/notes.md");
    let transcript = dir.path().join("projects/demo/abc.jsonl");
    let user_agents = dir.path().join("AGENTS.md");
    let local_agents = dir.path().join("AGENTS.local.md");
    let rules = dir.path().join(".cac/rules/style.md");
    assert!(is_memory_file(auto.to_str().unwrap()));
    assert!(is_memory_file(agent.to_str().unwrap()));
    assert!(is_memory_file(local_agent.to_str().unwrap()));
    assert!(is_memory_file(session.to_str().unwrap()));
    assert!(is_memory_file(transcript.to_str().unwrap()));
    assert!(!is_memory_file(user_agents.to_str().unwrap()));
    assert!(!is_memory_file(local_agents.to_str().unwrap()));
    assert!(!is_memory_file(rules.to_str().unwrap()));
    assert!(!is_memory_file(""));

    assert!(is_memory_directory(
        dir.path().join("auto-memory").to_str().unwrap()
    ));
    assert!(is_memory_directory(
        dir.path().join(".cac/agent-memory").to_str().unwrap()
    ));
    assert!(is_auto_managed_memory_pattern("session-memory/*.md"));
    assert!(is_auto_managed_memory_pattern("**/agent-memory/**"));
    assert!(!is_auto_managed_memory_pattern("**/AGENTS.md"));

    let command = format!("cat {}", auto.display());
    assert!(is_shell_command_targeting_memory(&command));
    assert!(!is_shell_command_targeting_memory("echo hello"));
}

/// SDV for delete whitelist.
/// # Brief
/// AutoMem and AgentMemory project/user are deletable; local, remote and
/// Managed/User/Project/Local files are forbidden.
#[test]
fn sdv_delete_whitelist() {
    let fixture = Fixture::new();
    let config = fixture.config();
    let auto_file = fixture.auto_mem.join("topic.md");
    let user_agent = fixture.memory_base.join("agent-memory/a/topic.md");
    let project_agent = fixture.project.join(".cac/agent-memory/a/topic.md");
    let local_agent = fixture.project.join(".cac/agent-memory-local/a/topic.md");
    let managed = fixture.managed.join("AGENTS.md");
    let user = fixture.home.join(".cac/AGENTS.md");
    let project = fixture.project.join("AGENTS.md");
    let local = fixture.project.join("AGENTS.local.md");
    let directory = fixture.project.to_str().unwrap();
    assert!(is_deletable_memory_path(
        auto_file.to_str().unwrap(),
        directory,
        &config
    ));
    assert!(is_deletable_memory_path(
        user_agent.to_str().unwrap(),
        directory,
        &config
    ));
    assert!(is_deletable_memory_path(
        project_agent.to_str().unwrap(),
        directory,
        &config
    ));
    for forbidden in [local_agent, managed, user, project, local] {
        assert!(
            !is_deletable_memory_path(forbidden.to_str().unwrap(), directory, &config),
            "should be forbidden: {}",
            forbidden.display()
        );
    }
    let mut remote = config.clone();
    remote.memory_base = Some(fixture.memory_base.join("remote"));
    remote.remote_memory_base = true;
    let remote_auto = remote
        .memory_base
        .as_ref()
        .unwrap()
        .join("projects/demo/memory/topic.md");
    remote.auto_memory_dir = Some(
        remote
            .memory_base
            .as_ref()
            .unwrap()
            .join("projects/demo/memory"),
    );
    assert!(!is_deletable_memory_path(
        remote_auto.to_str().unwrap(),
        directory,
        &remote
    ));
}

/// SDV for 7-stage discovery, pagination, stats and filtering.
/// # Brief
/// Verifies layer ordering/types, conditional rules, hidden/archive exclusion,
/// pagination contract and recallCount from memory-stats.
#[test]
fn sdv_discovery_layers_pagination_and_stats() {
    let fixture = Fixture::new();
    write_md(
        &fixture.managed.join("AGENTS.md"),
        "type: user\ndescription: managed",
        "m",
    );
    write_md(
        &fixture.managed.join("rules/managed-rule.md"),
        "type: user\ndescription: mr",
        "m",
    );
    write_md(
        &fixture.home.join(".cac/AGENTS.md"),
        "type: user\ndescription: user",
        "u",
    );
    write_md(
        &fixture.home.join(".cac/rules/user-rule.md"),
        "type: user\ndescription: ur",
        "u",
    );
    let additional_assets = fixture.root.path().join("additional-assets");
    write_md(
        &additional_assets.join("AGENTS.md"),
        "type: user\ndescription: additional",
        "a",
    );
    write_md(
        &fixture.project.join("AGENTS.md"),
        "type: project\ndescription: project",
        "p",
    );
    write_md(
        &fixture.project.join("AGENTS.local.md"),
        "type: project\ndescription: local",
        "l",
    );
    write_md(
        &fixture.project.join(".cac/rules/plain.md"),
        "type: project\ndescription: rule",
        "r",
    );
    write_md(
        &fixture.project.join(".cac/rules/conditional.md"),
        "type: project\ndescription: conditional\npaths:\n  - \"src/**/*.rs\"",
        "r",
    );
    let extra = fixture.root.path().join("extra-dir");
    write_md(
        &extra.join("AGENTS.md"),
        "type: user\ndescription: extra",
        "e",
    );
    fs::write(
        fixture.auto_mem.join("MEMORY.md"),
        "- [Topic](topic/a.md) — hook\n",
    )
    .unwrap();
    write_md(
        &fixture.auto_mem.join("topic/a.md"),
        "type: project\ndescription: auto",
        "a",
    );
    write_md(
        &fixture.auto_mem.join("nested/deep/b.md"),
        "type: project\ndescription: deep",
        "b",
    );
    fs::write(fixture.auto_mem.join(".hidden.md"), "hidden").unwrap();
    write_md(
        &fixture.auto_mem.join(".archive/old.md"),
        "type: project",
        "old",
    );
    fs::write(fixture.auto_mem.join("not-md.txt"), "x").unwrap();
    write_md(
        &fixture
            .memory_base
            .join("agent-memory/reviewer/user-agent.md"),
        "type: project\ndescription: agent user",
        "a",
    );
    write_md(
        &fixture
            .project
            .join(".cac/agent-memory/reviewer/project-agent.md"),
        "type: project\ndescription: agent project",
        "a",
    );

    let mut config = fixture.config();
    config.additional_assets_dir = Some(additional_assets);
    config.additional_directories = vec![extra];
    config.settings.include_conditional = true;
    fs::write(
        fixture.auto_mem.join("_recallStats.json"),
        serde_json::json!({
            "topic/a.md": {"recall_count": 3, "last_accessed_at_ms": 123}
        })
        .to_string(),
    )
    .unwrap();
    let stats = Arc::new(MemoryStatsService::new(Box::new(MemoryStatsStore::new(
        MemoryStatsConfig::default(),
    ))));
    let workspace = MemoryWorkspace::new(config).with_stats_service(stats);
    let directory = fixture.project.to_str().unwrap();
    let result = workspace.list_memory_files(directory, None, None).unwrap();
    assert_eq!(result.limit, None);
    assert_eq!(result.offset, 0);
    assert!(!result.has_more);
    assert_eq!(result.files.len() as u32, result.total);
    let names: Vec<String> = result
        .files
        .iter()
        .map(|file| {
            file.path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    for expected in [
        "AGENTS.md",
        "managed-rule.md",
        "user-rule.md",
        "plain.md",
        "conditional.md",
        "MEMORY.md",
        "a.md",
        "b.md",
        "user-agent.md",
        "project-agent.md",
    ] {
        assert!(
            names.iter().any(|name| name == expected),
            "missing {expected}: {names:?}"
        );
    }
    assert!(
        !names
            .iter()
            .any(|name| name == ".hidden.md" || name == "old.md" || name == "not-md.txt")
    );
    let types: Vec<MemoryType> = result.files.iter().map(|file| file.r#type).collect();
    assert!(types.contains(&MemoryType::Managed));
    assert!(types.contains(&MemoryType::User));
    assert!(types.contains(&MemoryType::Additional));
    assert!(types.contains(&MemoryType::Project));
    assert!(types.contains(&MemoryType::Local));
    assert!(types.contains(&MemoryType::AutoMem));
    assert!(types.contains(&MemoryType::AgentMemory));
    let first_managed = result
        .files
        .iter()
        .position(|file| file.r#type == MemoryType::Managed)
        .unwrap();
    let first_user = result
        .files
        .iter()
        .position(|file| file.r#type == MemoryType::User)
        .unwrap();
    assert!(first_managed < first_user);
    let auto = result
        .files
        .iter()
        .find(|file| file.path.ends_with("a.md") && file.r#type == MemoryType::AutoMem)
        .unwrap();
    assert_eq!(auto.recall_count, Some(3));
    assert!(result.files.iter().any(|file| {
        file.globs
            .as_ref()
            .is_some_and(|globs| globs.contains(&"src/**/*.rs".to_string()))
    }));

    let page = workspace
        .list_memory_files(directory, Some(2), Some(1))
        .unwrap();
    assert_eq!(page.files.len(), 2);
    assert_eq!(page.total, result.total);
    assert_eq!(page.offset, 1);
    assert_eq!(page.limit, Some(2));
    assert!(page.has_more);
    let tail = workspace
        .list_memory_files(directory, Some(5), Some(999))
        .unwrap();
    assert!(tail.files.is_empty());
    assert_eq!(tail.total, result.total);
    assert!(!tail.has_more);
    assert!(
        workspace
            .list_memory_files(directory, Some(501), None)
            .is_err()
    );
}

/// SDV for configuration source gates on discovery layers.
/// # Brief
/// Disabling user/additional/project/local setting sources hides those layers
/// while Managed and AutoMem discovery remain available.
#[test]
fn sdv_discovery_respects_user_additional_project_local_gates() {
    let fixture = Fixture::new();
    write_md(
        &fixture.managed.join("AGENTS.md"),
        "type: user\ndescription: managed",
        "m",
    );
    write_md(
        &fixture.home.join(".cac/AGENTS.md"),
        "type: user\ndescription: user",
        "u",
    );
    let additional_assets = fixture.root.path().join("additional-assets");
    write_md(
        &additional_assets.join("AGENTS.md"),
        "type: user\ndescription: additional",
        "a",
    );
    write_md(
        &fixture.project.join("AGENTS.md"),
        "type: project\ndescription: project",
        "p",
    );
    write_md(
        &fixture.project.join("AGENTS.local.md"),
        "type: project\ndescription: local",
        "l",
    );
    let mut config = fixture.config();
    config.additional_assets_dir = Some(additional_assets);
    config.settings.user_settings_enabled = false;
    config.settings.additional_settings_enabled = false;
    config.settings.project_settings_enabled = false;
    config.settings.local_settings_enabled = false;
    let workspace = MemoryWorkspace::new(config);
    let result = workspace
        .list_memory_files(fixture.project.to_str().unwrap(), None, None)
        .unwrap();
    let types: Vec<MemoryType> = result.files.iter().map(|file| file.r#type).collect();
    assert!(types.contains(&MemoryType::Managed));
    assert!(!types.contains(&MemoryType::User));
    assert!(!types.contains(&MemoryType::Additional));
    assert!(!types.contains(&MemoryType::Project));
    assert!(!types.contains(&MemoryType::Local));

    let mut enabled = fixture.config();
    enabled.additional_assets_dir = Some(fixture.root.path().join("additional-assets"));
    let workspace = MemoryWorkspace::new(enabled);
    let result = workspace
        .list_memory_files(fixture.project.to_str().unwrap(), None, None)
        .unwrap();
    let types: Vec<MemoryType> = result.files.iter().map(|file| file.r#type).collect();
    assert!(types.contains(&MemoryType::User));
    assert!(types.contains(&MemoryType::Additional));
    assert!(types.contains(&MemoryType::Project));
    assert!(types.contains(&MemoryType::Local));
}

/// SDV for recursive scan with timeout, maxFiles and stats.
/// # Brief
/// Excludes entrypoint/hidden/archive/non-md; sorts mtime descending and respects
/// maxFiles; timeout 0 returns timedOut=true; empty dir returns timedOut=false.
#[test]
fn sdv_scan_memory_files_status_timeout_and_limits() {
    let dir = tempfile::tempdir().unwrap();
    write_md(
        &dir.path().join("b.md"),
        "type: project\ndescription: second",
        "b",
    );
    write_md(
        &dir.path().join("a.md"),
        "type: project\ndescription: first",
        "a",
    );
    fs::write(dir.path().join("MEMORY.md"), "index").unwrap();
    fs::write(dir.path().join(".hidden.md"), "x").unwrap();
    write_md(&dir.path().join(".archive/old.md"), "type: project", "o");
    fs::write(dir.path().join("x.txt"), "x").unwrap();
    let mut stats = std::collections::HashMap::new();
    stats.insert(
        "a.md".into(),
        context_management_contracts::memory::MemoryStatEntry {
            recall_count: 4,
            last_accessed_at_ms: 99,
            ..Default::default()
        },
    );
    let result = scan_memory_files_with_status(
        dir.path().to_str().unwrap(),
        &ScanOptions {
            timeout_ms: Some(2000),
            max_files: Some(1),
            include_stats: Some(true),
        },
        &stats,
    )
    .unwrap();
    assert!(!result.timed_out);
    assert_eq!(result.headers.len(), 1);
    assert_eq!(result.headers[0].description, "first");
    assert_eq!(result.headers[0].recall_count, 4);
    assert_eq!(result.headers[0].last_accessed_at_ms, 99);

    let timed = scan_memory_files_with_status(
        dir.path().to_str().unwrap(),
        &ScanOptions {
            timeout_ms: Some(0),
            max_files: None,
            include_stats: None,
        },
        &stats,
    )
    .unwrap();
    assert!(timed.timed_out);
    assert!(timed.headers.is_empty());
    let empty = tempfile::tempdir().unwrap();
    let result = scan_memory_files_with_status(
        empty.path().to_str().unwrap(),
        &ScanOptions::default(),
        &stats,
    )
    .unwrap();
    assert!(!result.timed_out);
    assert!(result.headers.is_empty());
}
