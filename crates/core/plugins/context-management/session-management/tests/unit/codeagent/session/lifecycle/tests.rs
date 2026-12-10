use super::*;
use crate::support::{
    InMemoryBackend, RecordingEventSink, meta_service, test_config, transcript_service,
};
use context_management_contracts::session::session::SessionApi;

/// 测试台：真实契约层 + 内存转录后端、记录型事件订阅方与元数据假件，外加一个真实的 `Session`。
struct Harness {
    _dir: tempfile::TempDir,
    backend: InMemoryBackend,
    session: Session,
    sink: RecordingEventSink,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let backend = InMemoryBackend::new();
    let transcript = transcript_service(&backend);
    let (meta, _) = meta_service();
    let sink = RecordingEventSink {
        events: Arc::default(),
        fail: Arc::default(),
    };
    let session = Session::new(
        transcript,
        meta,
        Arc::new(sink.clone()),
        test_config(dir.path()),
    );
    Harness {
        _dir: dir,
        backend,
        session,
        sink,
    }
}

/// 在临时目录下建一个已存在的子目录。
fn directory(h: &Harness, name: &str) -> PathBuf {
    let path = h._dir.path().join(name);
    std::fs::create_dir(&path).unwrap();
    path
}

/// 以给定工作目录创建会话。
async fn create_in(h: &Harness, id: &str, cwd: &Path) -> SessionHandle {
    h.session
        .create_session(CreateSessionParams {
            session_id: Some(SessionId::from(id)),
            cwd: Some(cwd.to_path_buf()),
            ..Default::default()
        })
        .await
        .unwrap()
}

/// 读取形态的 init 条目（链字段抬到顶层），模拟本插件写入过的转录。
fn init_on_disk(session_id: &SessionId, cwd: &str, workspace_id: Option<&WorkspaceId>) -> Value {
    serde_json::json!({
        "type": "system",
        "isMeta": true,
        "uuid": "init-uuid",
        "session_id": session_id.as_str(),
        "parent_uuid": Value::Null,
        "timestamp": "2026-12-01T00:00:00.000Z",
        "cwd": cwd,
        "message": {
            "role": "system",
            "subtype": "init",
            "sessionId": session_id.as_str(),
            "cwd": cwd,
            "permissionMode": "default",
            "workspaceId": workspace_id.map(WorkspaceId::as_str),
            "parentSessionId": Value::Null,
            "version": "0.0.0-test",
        },
    })
}

#[test]
fn workspace_requires_at_least_one_of_id_and_cwd() {
    let error = new_workspace(None, None).unwrap_err();
    assert!(matches!(error, SessionError::InvalidInput(_)));
}

#[test]
fn a_cwd_only_workspace_is_valid() {
    let workspace = new_workspace(Some(PathBuf::from("/proj")), None).unwrap();
    assert_eq!(workspace.cwd.as_deref(), Some(Path::new("/proj")));
    assert_eq!(workspace.id, None);
}

#[tokio::test]
async fn create_with_a_cwd_registers_a_workspace_without_an_id() {
    let h = harness();
    let work = directory(&h, "work");
    let handle = create_in(&h, "s", &work).await;
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(work.as_path())
    );
    assert_eq!(handle.context.workspace.id, None);
    assert_eq!(handle.context.original_cwd, work);
    assert_eq!(h.session.get_cwd(&"s".into()).unwrap(), work);
    // 新建的会话：创建时的工作目录就是创建入参的目录。
    assert_eq!(h.session.get_create_cwd(&"s".into()).unwrap(), work);
    assert!(matches!(
        h.session.get_create_cwd(&"ghost".into()),
        Err(SessionError::NotFound)
    ));
    assert_eq!(h.session.get_workspace_id(&"s".into()).unwrap(), None);
    assert_eq!(
        h.session.get_workspace(&"s".into()).unwrap(),
        handle.context.workspace
    );
}

#[tokio::test]
async fn create_with_a_cwd_and_a_workspace_id_fills_the_id() {
    let h = harness();
    let work = directory(&h, "work");
    let handle = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some(SessionId::from("s")),
            cwd: Some(work.clone()),
            workspace_id: Some(WorkspaceId::from("team-a")),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        handle.context.workspace.id,
        Some(WorkspaceId::from("team-a"))
    );
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(work.as_path())
    );
    assert_eq!(
        h.session.get_workspace_id(&"s".into()).unwrap(),
        Some(WorkspaceId::from("team-a"))
    );
}

#[tokio::test]
async fn create_with_only_a_workspace_id_is_rejected() {
    let h = harness();
    let error = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some(SessionId::from("ws")),
            workspace_id: Some(WorkspaceId::from("team-a")),
            ..Default::default()
        })
        .await
        .unwrap_err();
    // 项目目录由 cwd 推导，工作区表尚未落地（`TODO(workspace-table)`）。
    assert!(matches!(
        error,
        SessionError::InvalidInput(reason)
            if reason == "cwd is required until the workspace table lands"
    ));
    assert_eq!(h.session.active_session_count(), 0);
    assert!(h.backend.created().is_empty());
}

#[tokio::test]
async fn change_cwd_moves_the_workspace_cwd_and_keeps_the_created_directory() {
    let h = harness();
    let work = directory(&h, "work");
    create_in(&h, "s", &work).await;
    let previous = h
        .session
        .change_cwd(&"s".into(), PathBuf::from("/next"))
        .unwrap();
    assert_eq!(previous, work);
    assert_eq!(h.session.get_cwd(&"s".into()).unwrap(), Path::new("/next"));
    let workspace = h.session.get_workspace(&"s".into()).unwrap();
    assert_eq!(workspace.cwd.as_deref(), Some(Path::new("/next")));
    // 创建时的工作目录与项目目录不随 `cd` 改变。
    assert_eq!(h.session.get_create_cwd(&"s".into()).unwrap(), work);
    let project_dir = h
        .session
        .with_entry(&"s".into(), |entry| {
            entry.context.session_project_dir.clone()
        })
        .unwrap();
    assert_eq!(
        project_dir,
        test_config(h._dir.path()).session_project_dir(&work)
    );
}

#[tokio::test]
async fn a_workspace_with_only_an_id_reports_the_pending_workspace_table() {
    let h = harness();
    let sid = SessionId::from("ws");
    // 创建路径当前拒绝只有工作区标识的入参，只有恢复会产出这种条目；这里直接登记一份。
    h.session.write_registry().unwrap().insert(SessionEntry {
        context: SessionContext {
            session_id: sid.clone(),
            workspace: SessionDirectory {
                id: Some(WorkspaceId::from("team-a")),
                cwd: None,
            },
            original_cwd: PathBuf::new(),
            session_project_dir: PathBuf::new(),
            parent_session_id: None,
        },
        log: MessageLog::new(),
        generation: 1,
        created_at_ms: 0,
        permission_mode: PermissionMode::Default,
        disable_persistence: true,
        init_uuid: None,
        disposed: false,
        write_lock: Arc::default(),
    });
    let workspace = h.session.get_workspace(&sid).unwrap();
    assert_eq!(workspace.id, Some(WorkspaceId::from("team-a")));
    assert_eq!(workspace.cwd, None);
    assert_eq!(
        h.session.get_workspace_id(&sid).unwrap(),
        Some(WorkspaceId::from("team-a"))
    );
    // cwd 与创建时的工作目录都需按工作区表补全（`TODO(workspace-table)`），变更前没有旧值。
    assert!(matches!(
        h.session.get_cwd(&sid),
        Err(SessionError::Internal(reason))
            if reason == "workspace table lookup is not implemented"
    ));
    assert!(matches!(
        h.session.get_create_cwd(&sid),
        Err(SessionError::Internal(reason))
            if reason == "workspace table lookup is not implemented"
    ));
    assert!(matches!(
        h.session.get_cwd(&sid),
        Err(SessionError::Internal(reason))
            if reason == "workspace table lookup is not implemented"
    ));
    assert!(matches!(
        h.session.change_cwd(&sid, PathBuf::from("/next")),
        Err(SessionError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn open_restores_the_workspace_from_the_init_entry() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![init_on_disk(
            &sid,
            "/proj",
            Some(&WorkspaceId::from("team-a")),
        )],
    );
    let handle = h.session.open_session(&sid, None).await.unwrap();
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(Path::new("/proj"))
    );
    assert_eq!(
        handle.context.workspace.id,
        Some(WorkspaceId::from("team-a"))
    );
    assert_eq!(handle.context.original_cwd, Path::new("/proj"));
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/proj"));
    // 创建时的工作目录取 init 条目记录的目录：打开会话时读到，不随之后的 `cd` 改变。
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), Path::new("/proj"));
    h.session
        .change_cwd(&sid, PathBuf::from("/after-cd"))
        .unwrap();
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/after-cd"));
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), Path::new("/proj"));
    assert_eq!(
        h.session.get_workspace_id(&sid).unwrap(),
        Some(WorkspaceId::from("team-a"))
    );
}

/// 打开会话时覆写工作目录只改变当前工作目录：创建时的工作目录仍是 init 条目记录的目录。
#[tokio::test]
async fn open_with_a_cwd_override_keeps_the_init_directory_as_the_created_one() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend
        .seed(&sid, vec![init_on_disk(&sid, "/proj", None)]);
    h.session
        .open_session(&sid, Some(PathBuf::from("/override")))
        .await
        .unwrap();
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/override"));
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), Path::new("/proj"));
}

#[tokio::test]
async fn open_restores_a_workspace_id_without_a_recorded_cwd() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![init_on_disk(&sid, "", Some(&WorkspaceId::from("team-a")))],
    );
    let handle = h.session.open_session(&sid, None).await.unwrap();
    assert_eq!(
        handle.context.workspace.id,
        Some(WorkspaceId::from("team-a"))
    );
    assert_eq!(handle.context.workspace.cwd, None);
    // 只有工作区标识时创建时的工作目录与项目目录为空路径（`TODO(workspace-table)`）。
    assert!(handle.context.original_cwd.as_os_str().is_empty());
    assert!(handle.context.session_project_dir.as_os_str().is_empty());
    assert!(h.sink.events.lock().unwrap().iter().any(|event| matches!(
        event,
        crate::support::RecordedEvent::StateRestored(payload)
            if payload.session_id == sid && payload.cwd.as_os_str().is_empty()
    )));
    assert!(matches!(
        h.session.get_cwd(&sid),
        Err(SessionError::Internal(reason))
            if reason == "workspace table lookup is not implemented"
    ));
    assert!(matches!(
        h.session.get_create_cwd(&sid),
        Err(SessionError::Internal(reason))
            if reason == "workspace table lookup is not implemented"
    ));
}
