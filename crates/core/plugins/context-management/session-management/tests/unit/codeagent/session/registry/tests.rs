use super::*;
use std::path::PathBuf;

fn entry(session_id: &str, generation: u64) -> SessionEntry {
    let cwd = std::path::PathBuf::from("/proj");
    SessionEntry {
        context: SessionContext {
            session_id: SessionId::from(session_id),
            original_cwd: cwd.clone(),
            session_project_dir: std::path::PathBuf::from("/projects/-proj"),
            workspace: context_management_contracts::session::SessionDirectory {
                id: None,
                cwd: Some(cwd),
            },
            parent_session_id: None,
        },
        log: MessageLog::new(),
        generation,
        created_at_ms: 0,
        permission_mode: PermissionMode::Default,
        disable_persistence: false,
        init_uuid: None,
        disposed: false,
        write_lock: Arc::default(),
    }
}

#[test]
fn workspace_cwd_falls_back_to_the_original_directory() {
    // 工作区只有 `id` 时 `workspace.cwd` 为空，回退到原目录（只有 `id` 的会话原目录为空路径）。
    let mut entry = entry("s", 1);
    entry.context.workspace.cwd = None;
    assert_eq!(entry.workspace_cwd(), Path::new("/proj"));

    entry.context.original_cwd = std::path::PathBuf::new();
    assert_eq!(entry.workspace_cwd(), Path::new(""));
}

#[test]
fn inserting_a_registered_id_keeps_the_existing_entry() {
    let mut registry = Registry::default();
    assert!(registry.insert(entry("s", 1)));

    // 重复登记只报告冲突：原条目（代次 1）原样保留，不被新条目覆盖。
    assert!(!registry.insert(entry("s", 2)));
    let kept = registry
        .get(&SessionId::from("s"))
        .expect("the session stays registered");
    assert_eq!(kept.generation, 1);
    assert_eq!(registry.len(), 1);
}
