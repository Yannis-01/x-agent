//! SDV for memory-agents path resolution, injection, snapshots and inheritance.
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use codeagent_plugin_memory_management::memory_agents::{
    MemoryAgents, MemoryAgentsConfig, inherited_spawn_env_with, resolve_agents_config,
    resolve_auto_memory_dir, sanitize_agent_type_for_path,
};
use context_management_contracts::memory::{
    AgentMemoryScope, CustomAgentDefinition, MemoryError, SnapshotAction,
};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(condition());
}

fn config(home: &Path) -> MemoryAgentsConfig {
    MemoryAgentsConfig {
        home_dir: Some(home.join("home")),
        memory_base: Some(home.join("home/.cac")),
        remote_memory_base: false,
        auto_memory_enabled: true,
        include_external: false,
    }
}

#[test]
fn env_disable_overrides_auto_memory_enabled_from_settings() {
    let base = MemoryAgentsConfig::default();
    let resolved = resolve_agents_config(&base, Some(true), true);
    assert!(!resolved.auto_memory_enabled);
    let resolved = resolve_agents_config(&base, Some(false), false);
    assert!(!resolved.auto_memory_enabled);
    let resolved = resolve_agents_config(&base, Some(true), false);
    assert!(resolved.auto_memory_enabled);
    let resolved = resolve_agents_config(&base, None, false);
    assert!(resolved.auto_memory_enabled);
}

fn project_fixture() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    fs::create_dir_all(project.join(".cac")).unwrap();
    let home = tempfile::tempdir().unwrap();
    (root, home, project)
}

#[test]
fn resolves_three_scopes_and_sanitizes_colons() {
    let (_root, home, project) = project_fixture();
    let dir = project.to_string_lossy().into_owned();
    let agents = MemoryAgents::new(config(home.path()));
    assert_eq!(
        sanitize_agent_type_for_path("my-plugin:my-agent").unwrap(),
        "my-plugin-my-agent"
    );
    assert!(sanitize_agent_type_for_path("../escape").is_err());
    let user = agents
        .get_agent_memory_dir("my-plugin:my-agent", AgentMemoryScope::User, &dir)
        .unwrap();
    assert_eq!(
        Path::new(&user),
        home.path()
            .join("home/.cac/agent-memory/my-plugin-my-agent")
    );
    let project_dir = agents
        .get_agent_memory_dir("my-plugin:my-agent", AgentMemoryScope::Project, &dir)
        .unwrap();
    assert_eq!(
        Path::new(&project_dir),
        project.join(".cac/agent-memory/my-plugin-my-agent")
    );
    let local = agents
        .get_agent_memory_dir("my-plugin:my-agent", AgentMemoryScope::Local, &dir)
        .unwrap();
    assert_eq!(
        Path::new(&local),
        project.join(".cac/agent-memory-local/my-plugin-my-agent")
    );
    let entry = agents
        .get_agent_memory_entrypoint("a", AgentMemoryScope::Project, &dir)
        .unwrap();
    assert!(entry.ends_with("MEMORY.md"));
}

#[test]
fn remote_local_uses_projects_namespace_and_canonical_root() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("repo");
    fs::create_dir_all(project.join(".git")).unwrap();
    let worktree = root.path().join("repo-wt");
    fs::create_dir_all(worktree.join(".git")).unwrap();
    fs::write(worktree.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let remote = root.path().join("remote");
    let home = tempfile::tempdir().unwrap();
    let mut cfg = config(home.path());
    cfg.memory_base = Some(remote.clone());
    cfg.remote_memory_base = true;
    let agents = MemoryAgents::new(cfg);
    let dir = project.to_string_lossy().into_owned();
    let local = agents
        .get_agent_memory_dir("agent-a", AgentMemoryScope::Local, &dir)
        .unwrap();
    assert!(local.contains("projects"));
    assert!(local.contains("agent-memory-local"));
    assert!(Path::new(&local).starts_with(&remote));
}

#[test]
fn path_ownership_normalizes_traversal() {
    let (_root, home, project) = project_fixture();
    let dir = project.to_string_lossy().into_owned();
    let agents = MemoryAgents::new(config(home.path()));
    let memory_dir = agents
        .get_agent_memory_dir("agent-a", AgentMemoryScope::Project, &dir)
        .unwrap();
    write(&Path::new(&memory_dir).join("MEMORY.md"), "memory\n");
    assert!(agents.is_agent_memory_path(
        &Path::new(&memory_dir).join("note.md").to_string_lossy(),
        &dir
    ));
    let escape = Path::new(&memory_dir)
        .join("../../outside.md")
        .to_string_lossy()
        .into_owned();
    assert!(!agents.is_agent_memory_path(&escape, &dir));
    assert!(!agents.is_agent_memory_path(&project.join("other.md").to_string_lossy(), &dir));
}

#[test]
fn list_get_delete_and_targeted_scope_permissions() {
    let (_root, home, project) = project_fixture();
    let dir = project.to_string_lossy().into_owned();
    let agents = MemoryAgents::new(config(home.path()));
    let project_memory = agents
        .get_agent_memory_dir("agent-a", AgentMemoryScope::Project, &dir)
        .unwrap();
    let project_file = Path::new(&project_memory).join("note.md");
    write(&project_file, "---\ndescription: note\n---\nbody\n");
    let list = agents
        .list_agent_memories("agent-a", AgentMemoryScope::Project, &dir, None, None)
        .unwrap();
    assert_eq!(list.total, 1_u32);
    let got = agents
        .get_agent_memory("agent-a", AgentMemoryScope::Project, &dir, "note.md")
        .unwrap();
    assert_eq!(got.content, "body");
    let error = agents
        .get_agent_memory("agent-a", AgentMemoryScope::Project, &dir, "../escape.md")
        .unwrap_err();
    assert!(matches!(error, MemoryError::PathForbidden(_)));

    let local_memory = agents
        .get_agent_memory_dir("agent-a", AgentMemoryScope::Local, &dir)
        .unwrap();
    let local_file = Path::new(&local_memory).join("local.md");
    write(&local_file, "local\n");
    let error = agents
        .delete_agent_memory("agent-a", AgentMemoryScope::Local, &dir, "local.md")
        .unwrap_err();
    assert!(matches!(error, MemoryError::PathForbidden(_)));
    agents
        .delete_agent_memory("agent-a", AgentMemoryScope::Project, &dir, "note.md")
        .unwrap();
    assert!(!project_file.exists());
}

#[test]
fn tool_list_is_never_modified_and_system_prompt_stays_lazy() {
    let (_root, home, project) = project_fixture();
    let dir = project.to_string_lossy().into_owned();
    let agents = MemoryAgents::new(config(home.path()));
    assert_eq!(
        agents
            .inject_memory_tools(
                Some(vec!["Read".into(), "Bash".into()]),
                Some(AgentMemoryScope::User)
            )
            .unwrap(),
        Some(vec!["Read".into(), "Bash".into()])
    );
    assert_eq!(
        agents
            .inject_memory_tools(
                Some(vec!["Read".into(), "Write".into(), "Edit".into()]),
                Some(AgentMemoryScope::User)
            )
            .unwrap(),
        Some(vec!["Read".into(), "Write".into(), "Edit".into()])
    );
    assert_eq!(
        agents
            .inject_memory_tools(Some(vec!["Read".into()]), None)
            .unwrap(),
        Some(vec!["Read".into()])
    );
    assert_eq!(
        agents
            .inject_memory_tools(None, Some(AgentMemoryScope::User))
            .unwrap(),
        None
    );

    let user_dir = agents
        .get_agent_memory_dir("agent-a", AgentMemoryScope::User, &dir)
        .unwrap();
    write(&Path::new(&user_dir).join("note.md"), "note\n");
    write(
        &Path::new(&user_dir).join("MEMORY.md"),
        "- [note](note.md)\n- [dangling](gone.md)\n",
    );
    let prompt = agents
        .build_system_prompt("base", "agent-a", Some(AgentMemoryScope::User), &dir)
        .unwrap();
    assert!(prompt.starts_with("base\n\n"));
    assert!(prompt.contains("keep learnings general"));
    assert!(prompt.contains("- [note](note.md)"));
    // AR-AGM-L01/L03: dangling cleanup is fire-and-forget; the first sync
    // prompt returns before maintenance removes the dangling pointer.
    assert!(prompt.contains("gone.md"));
    assert!(!prompt.contains("currently empty"));
    let index_path = Path::new(&user_dir).join("MEMORY.md");
    wait_until(|| {
        fs::read_to_string(&index_path)
            .map(|content| !content.contains("gone.md"))
            .unwrap_or(false)
    });
    let refreshed = agents
        .build_system_prompt("base", "agent-a", Some(AgentMemoryScope::User), &dir)
        .unwrap();
    assert!(!refreshed.contains("gone.md"));
    assert!(refreshed.contains("- [note](note.md)"));
    let unchanged = agents
        .build_system_prompt("base", "agent-a", None, &dir)
        .unwrap();
    assert_eq!(unchanged, "base");
    let getter = agents.system_prompt_getter(
        "base".into(),
        "agent-a".into(),
        Some(AgentMemoryScope::User),
        dir.clone(),
    );
    assert!(getter().unwrap().contains("keep learnings general"));

    let mut disabled_cfg = config(home.path());
    disabled_cfg.auto_memory_enabled = false;
    let disabled = MemoryAgents::new(disabled_cfg);
    assert_eq!(
        disabled
            .inject_memory_tools(Some(vec!["Read".into()]), Some(AgentMemoryScope::User))
            .unwrap(),
        Some(vec!["Read".into()])
    );
    assert_eq!(
        disabled
            .build_system_prompt("base", "agent-a", Some(AgentMemoryScope::User), &dir)
            .unwrap(),
        "base"
    );
}

#[test]
fn load_prompt_is_non_blocking_and_runs_maintenance_in_background() {
    let (_root, home, project) = project_fixture();
    let dir = project.to_string_lossy().into_owned();
    let agents = MemoryAgents::new(config(home.path()));
    let user_dir = agents
        .get_agent_memory_dir("agent-bg", AgentMemoryScope::User, &dir)
        .unwrap();
    assert!(!Path::new(&user_dir).exists());
    let start = Instant::now();
    let prompt = agents
        .load_agent_memory_prompt("agent-bg", AgentMemoryScope::User, &dir)
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert!(prompt.contains("currently empty"));
    wait_until(|| Path::new(&user_dir).is_dir());

    let blocked = home.path().join("blocked-base");
    write(&blocked, "not a directory");
    let mut blocked_config = config(home.path());
    blocked_config.memory_base = Some(blocked);
    let blocked_agents = MemoryAgents::new(blocked_config);
    let prompt = blocked_agents
        .load_agent_memory_prompt("agent-bad", AgentMemoryScope::User, &dir)
        .unwrap();
    assert!(prompt.contains("# Agent memory"));
}

#[test]
fn snapshot_three_states_initialize_and_batch_only_user() {
    let (_root, home, project) = project_fixture();
    let dir = project.to_string_lossy().into_owned();
    let agents = MemoryAgents::new(config(home.path()));
    let snapshot_dir = agents.get_snapshot_dir_for_agent("agent-a", &dir).unwrap();
    write(
        &Path::new(&snapshot_dir).join("snapshot.json"),
        r#"{"updatedAt":"2025-01-02T00:00:00Z"}"#,
    );
    write(
        &Path::new(&snapshot_dir).join("memory.md"),
        "shared memory\n",
    );
    write(
        &Path::new(&snapshot_dir).join("nested/deep.md"),
        "must not copy\n",
    );
    let check = agents
        .check_agent_memory_snapshot("agent-a", AgentMemoryScope::User, &dir)
        .unwrap();
    assert_eq!(check.action, SnapshotAction::Initialize);
    assert_eq!(
        check.snapshot_timestamp.as_deref(),
        Some("2025-01-02T00:00:00Z")
    );
    agents
        .initialize_from_snapshot(
            "agent-a",
            AgentMemoryScope::User,
            &dir,
            "2025-01-02T00:00:00Z",
        )
        .unwrap();
    let local_dir = agents
        .get_agent_memory_dir("agent-a", AgentMemoryScope::User, &dir)
        .unwrap();
    assert_eq!(
        fs::read_to_string(Path::new(&local_dir).join("memory.md")).unwrap(),
        "shared memory\n"
    );
    assert!(!Path::new(&local_dir).join("snapshot.json").exists());
    assert!(!Path::new(&local_dir).join("nested/deep.md").exists());
    let synced = fs::read_to_string(Path::new(&local_dir).join(".snapshot-synced.json")).unwrap();
    assert!(synced.contains("2025-01-02T00:00:00Z"));
    let check = agents
        .check_agent_memory_snapshot("agent-a", AgentMemoryScope::User, &dir)
        .unwrap();
    assert_eq!(check.action, SnapshotAction::None);

    write(
        &Path::new(&snapshot_dir).join("snapshot.json"),
        r#"{"updatedAt":"2025-02-02T00:00:00Z"}"#,
    );
    let check = agents
        .check_agent_memory_snapshot("agent-a", AgentMemoryScope::User, &dir)
        .unwrap();
    assert_eq!(check.action, SnapshotAction::PromptUpdate);
    assert_eq!(
        agents
            .check_agent_memory_snapshot("agent-a", AgentMemoryScope::Project, &dir)
            .unwrap()
            .action,
        SnapshotAction::None
    );

    let agents_in = vec![
        CustomAgentDefinition {
            agent_type: "agent-b".into(),
            memory: Some(AgentMemoryScope::User),
            pending_snapshot_update: None,
        },
        CustomAgentDefinition {
            agent_type: "agent-c".into(),
            memory: Some(AgentMemoryScope::Project),
            pending_snapshot_update: None,
        },
        CustomAgentDefinition {
            agent_type: "agent-a".into(),
            memory: Some(AgentMemoryScope::User),
            pending_snapshot_update: None,
        },
    ];
    let updated = agents
        .initialize_agent_memory_snapshots(agents_in, &dir)
        .unwrap();
    assert!(updated[0].pending_snapshot_update.is_none());
    assert!(updated[1].pending_snapshot_update.is_none());
    assert_eq!(
        updated[2]
            .pending_snapshot_update
            .as_ref()
            .map(|pending| pending.snapshot_timestamp.as_str()),
        Some("2025-02-02T00:00:00Z")
    );
}

#[test]
fn spawn_env_and_auto_memory_root_share_canonical_git_root() {
    assert_eq!(
        inherited_spawn_env_with(Some("/remote/mem")),
        vec![(
            "CODEAGENT3_REMOTE_MEMORY_DIR".to_string(),
            "/remote/mem".to_string()
        )]
    );
    assert!(inherited_spawn_env_with(None).is_empty());

    let root = tempfile::tempdir().unwrap();
    let main = root.path().join("repo");
    fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
    let worktree = root.path().join("worktree");
    fs::create_dir_all(&worktree).unwrap();
    write(
        &worktree.join(".git"),
        &format!("gitdir: {}\n", main.join(".git/worktrees/wt").display()),
    );
    let home = tempfile::tempdir().unwrap();
    let cfg = config(home.path());
    assert_eq!(
        resolve_auto_memory_dir(&cfg, &main.to_string_lossy()),
        resolve_auto_memory_dir(&cfg, &worktree.to_string_lossy())
    );
    assert_eq!(
        codeagent_plugin_memory_management::memory_auto_workspace::resolve_memory_dir(
            &main.to_string_lossy(),
            None
        ),
        codeagent_plugin_memory_management::memory_auto_workspace::resolve_memory_dir(
            &worktree.to_string_lossy(),
            None
        )
    );
}

#[test]
fn disabled_auto_memory_skips_snapshot_initialization() {
    let (_root, home, project) = project_fixture();
    let dir = project.to_string_lossy().into_owned();
    let mut disabled_cfg = config(home.path());
    disabled_cfg.auto_memory_enabled = false;
    let agents = MemoryAgents::new(disabled_cfg);
    let snapshot_dir = agents
        .get_snapshot_dir_for_agent("agent-off", &dir)
        .unwrap();
    write(
        &Path::new(&snapshot_dir).join("snapshot.json"),
        r#"{"updatedAt":"2025-03-01T00:00:00Z"}"#,
    );
    write(
        &Path::new(&snapshot_dir).join("MEMORY.md"),
        "snapshot body\n",
    );
    let input = vec![CustomAgentDefinition {
        agent_type: "agent-off".into(),
        memory: Some(AgentMemoryScope::User),
        pending_snapshot_update: None,
    }];
    let output = agents
        .initialize_agent_memory_snapshots(input.clone(), &dir)
        .unwrap();
    assert_eq!(output, input);
    let local_dir = agents
        .get_agent_memory_dir("agent-off", AgentMemoryScope::User, &dir)
        .unwrap();
    assert!(!Path::new(&local_dir).exists());
}
