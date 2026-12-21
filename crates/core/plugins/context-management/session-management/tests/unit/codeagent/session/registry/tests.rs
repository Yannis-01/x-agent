use super::*;
use std::path::PathBuf;

fn entry(session_id: &str, generation: u64) -> SessionEntry {
    let cwd = PathBuf::from("/proj");
    SessionEntry {
        context: SessionContext {
            session_id: SessionId::from(session_id),
            original_cwd: cwd.clone(),
            session_cwd: cwd.clone(),
            session_project_dir: PathBuf::from("/projects/-proj"),
            workspace: context_management_contracts::session::SessionDirectory {
                id: None,
                cwd: Some(cwd),
            },
            parent_session_id: None,
        },
        log: ViewLog::new(std::env::temp_dir().join("codeagent-test-swap"), 0),
        summary: None,
        generation,
        created_at_ms: 0,
        permission_mode: PermissionMode::Default,
        disable_persistence: false,
        parent_type: None,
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
fn scope_cwd_prefers_the_real_directory_over_the_worktree_directory() {
    // worktree 的临时切换只改 `workspace.cwd`：事件作用域仍绑在真实工作目录上。
    let mut entry = entry("s", 1);
    entry.context.session_cwd = PathBuf::from("/real");
    entry.context.workspace.cwd = Some(PathBuf::from("/real/.agents/worktrees/w"));
    assert_eq!(scope_cwd(&entry.context), Path::new("/real"));
}

#[test]
fn scope_cwd_falls_back_to_the_workspace_directory_for_old_data() {
    // 旧数据没有真实目录（空路径）时回退当前工作目录。
    let mut entry = entry("s", 1);
    entry.context.session_cwd = PathBuf::new();
    assert_eq!(scope_cwd(&entry.context), Path::new("/proj"));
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

/// 带父会话的派发形态子代理会话：`parent_session_id` 加 `ParentType::Parent`。
fn child_entry(session_id: &str, parent: &str) -> SessionEntry {
    let mut entry = entry(session_id, 1);
    entry.context.parent_session_id = Some(SessionId::from(parent));
    entry.parent_type = Some(ParentType::Parent);
    entry
}

#[test]
fn descendants_are_collected_deepest_first() {
    let mut registry = Registry::default();
    assert!(registry.insert(entry("parent", 1)));
    assert!(registry.insert(child_entry("child", "parent")));
    assert!(registry.insert(child_entry("grandchild", "child")));
    assert!(registry.insert(entry("unrelated", 1)));

    // 深层在前、直接下级最后：关闭方按这个顺序销毁，父会话最后收尾。
    assert_eq!(
        registry.descendants(&SessionId::from("parent")),
        vec![SessionId::from("grandchild"), SessionId::from("child")]
    );
    // 叶子没有下级；无关会话不在别人的闭包里。
    assert!(
        registry
            .descendants(&SessionId::from("grandchild"))
            .is_empty()
    );
    assert!(
        registry
            .descendants(&SessionId::from("unrelated"))
            .is_empty()
    );
}

#[test]
fn descendants_ignore_self_reference_and_cycles() {
    let mut registry = Registry::default();
    // 自己指自己、两个会话互指：闭包既不把根会话当成自己的下级，也不会绕不出去。
    assert!(registry.insert(child_entry("loop", "loop")));
    assert!(registry.insert(child_entry("a", "b")));
    assert!(registry.insert(child_entry("b", "a")));

    assert!(registry.descendants(&SessionId::from("loop")).is_empty());
    assert_eq!(
        registry.descendants(&SessionId::from("a")),
        vec![SessionId::from("b")]
    );
}

#[test]
fn descendants_skip_sessions_that_do_not_belong_to_the_parent() {
    let mut registry = Registry::default();
    assert!(registry.insert(entry("parent", 1)));
    assert!(registry.insert(child_entry("child", "parent")));
    // fork 派生出来的分支是独立会话、旧转录缺 `parentType` 的会话同样独立：两者都留在注册表里。
    let mut branch = entry("branch", 1);
    branch.context.parent_session_id = Some(SessionId::from("parent"));
    branch.parent_type = Some(ParentType::ForkRoot);
    assert!(registry.insert(branch));
    let mut legacy = entry("legacy", 1);
    legacy.context.parent_session_id = Some(SessionId::from("parent"));
    assert!(registry.insert(legacy));

    assert_eq!(
        registry.descendants(&SessionId::from("parent")),
        vec![SessionId::from("child")]
    );
}
