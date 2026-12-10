use super::*;
use context_management_contracts::session::SessionDirectory;
use std::path::PathBuf;

fn entry(session_id: &str, generation: u64) -> SessionEntry {
    let cwd = PathBuf::from("/proj");
    SessionEntry {
        context: SessionContext {
            session_id: SessionId::from(session_id),
            workspace: SessionDirectory {
                id: None,
                cwd: Some(cwd.clone()),
            },
            original_cwd: cwd.clone(),
            session_project_dir: cwd,
            parent_session_id: None,
        },
        log: MessageLog::new(),
        generation,
        created_at_ms: 0,
        permission_mode: PermissionMode::Default,
        workspace_id: None,
        disable_persistence: false,
        init_uuid: None,
        disposed: false,
        write_lock: Arc::default(),
    }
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
