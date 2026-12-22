use super::*;
use crate::codeagent::session::view_log::ViewLog;
use crate::support::{
    InMemoryBackend, RecordedEvent, RecordingEventSink, meta_service, stored_cwd, test_config,
    transcript_service_with_pending, user_message,
};
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::session::{CreateSessionParams, SessionApi};
use serde_json::Value;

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
    let (transcript, pending) = transcript_service_with_pending(&backend);
    let (meta, _) = meta_service();
    let sink = RecordingEventSink {
        events: Arc::default(),
        fail: Arc::default(),
        bindings: Arc::default(),
    };
    let session = Session::new(
        transcript,
        meta,
        Arc::new(sink.clone()),
        test_config(dir.path()),
        pending,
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

#[tokio::test]
async fn create_with_a_cwd_registers_a_workspace_without_an_id() {
    let h = harness();
    let work = directory(&h, "work");
    let handle = create_in(&h, "s", &work).await;
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(stored_cwd(&work).as_path())
    );
    assert_eq!(handle.context.workspace.id, None);
    assert_eq!(handle.context.original_cwd, stored_cwd(&work));
    assert_eq!(h.session.get_cwd(&"s".into()).unwrap(), stored_cwd(&work));
    // 新建的会话：创建时的工作目录就是创建入参的目录。
    assert_eq!(
        h.session.get_create_cwd(&"s".into()).unwrap(),
        stored_cwd(&work)
    );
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

/// 关闭事件必须带上关闭时的当前工作目录：取值发生在从注册表移除条目之前。
#[tokio::test]
async fn closed_payload_carries_the_current_working_directory() {
    let h = harness();
    let work = directory(&h, "work");
    create_in(&h, "s", &work).await;
    h.session
        .close_session(&"s".into(), Some(SessionCloseReason::UserRequest))
        .await
        .unwrap();
    let events = h.sink.events.lock().unwrap();
    let closed = events.iter().find_map(|event| match event {
        RecordedEvent::Closed(session_id, payload) if session_id.as_str() == "s" => Some(payload),
        _ => None,
    });
    assert_eq!(
        closed.expect("closed event emitted").cwd.as_deref(),
        Some(stored_cwd(&work).as_path())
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
        Some(stored_cwd(&work).as_path())
    );
    assert_eq!(
        h.session.get_workspace_id(&"s".into()).unwrap(),
        Some(WorkspaceId::from("team-a"))
    );
}

/// 只给工作区标识：工作目录按设计缺省规则取 process.cwd()，标识只记录、不参与定位。
///
/// 依据：`详细设计-内核-上下文-会话管理.md` AR-SE-10「cwd 缺省回退 process.cwd()」；
/// `系统设计-内核-上下文-会话-会话数据管理.md` §session.get「`workspace` …当前不参与定位」。
#[tokio::test]
async fn create_with_only_a_workspace_id_uses_the_process_cwd() {
    let h = harness();
    let handle = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some(SessionId::from("ws")),
            workspace_id: Some(WorkspaceId::from("team-a")),
            ..Default::default()
        })
        .await
        .unwrap();
    let process_cwd = resolve_cwd(None).unwrap();
    assert_eq!(
        handle.context.workspace.id,
        Some(WorkspaceId::from("team-a"))
    );
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(process_cwd.as_path()),
        "工作目录回退 process.cwd()"
    );
    assert_eq!(handle.context.original_cwd, process_cwd);
    assert_eq!(
        handle.context.session_project_dir,
        h.session.config().session_project_dir(&process_cwd),
        "项目目录由回退后的工作目录推导"
    );
    assert_eq!(h.session.get_cwd(&"ws".into()).unwrap(), process_cwd);
    assert_eq!(h.session.get_create_cwd(&"ws".into()).unwrap(), process_cwd);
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
    assert_eq!(previous, stored_cwd(&work));
    assert_eq!(h.session.get_cwd(&"s".into()).unwrap(), Path::new("/next"));
    let workspace = h.session.get_workspace(&"s".into()).unwrap();
    assert_eq!(workspace.cwd.as_deref(), Some(Path::new("/next")));
    // 创建时的工作目录不随 `cd` 改变；项目目录（数据所在目录）与当前工作目录一起更新。
    assert_eq!(
        h.session.get_create_cwd(&"s".into()).unwrap(),
        stored_cwd(&work)
    );
    assert_eq!(
        h.session
            .with_entry(&"s".into(), |entry| {
                entry.context.session_project_dir.clone()
            })
            .unwrap(),
        test_config(h._dir.path()).session_project_dir(Path::new("/next")),
        "cd 之后项目目录跟着当前工作目录走"
    );
}

/// 真实工作目录（`session_cwd`）只在 `cd` 时改变：worktree 的临时切换只改当前工作目录。
#[tokio::test]
async fn only_cd_moves_the_real_directory() {
    let h = harness();
    let work = directory(&h, "work");
    create_in(&h, "s", &work).await;
    let real = |h: &Harness| {
        h.session
            .with_entry(&"s".into(), |entry| entry.context.session_cwd.clone())
            .unwrap()
    };
    assert_eq!(real(&h), stored_cwd(&work), "创建时真实目录就是创建目录");

    let temporary = directory(&h, "worktree");
    let previous = h
        .session
        .change_current_cwd(&"s".into(), temporary.clone())
        .unwrap();
    assert_eq!(previous, stored_cwd(&work));
    assert_eq!(
        h.session.get_cwd(&"s".into()).unwrap(),
        temporary,
        "当前目录切换改当前工作目录"
    );
    assert_eq!(real(&h), stored_cwd(&work), "当前目录切换不改真实目录");
    assert_eq!(
        h.session.get_session_cwd(&"s".into()).unwrap(),
        stored_cwd(&work),
        "真实工作目录查询保持原目录"
    );
    assert_eq!(
        h.session.get_create_cwd(&"s".into()).unwrap(),
        stored_cwd(&work),
        "当前目录切换不改创建目录"
    );
    assert_eq!(
        h.session
            .with_entry(&"s".into(), |entry| {
                entry.context.session_project_dir.clone()
            })
            .unwrap(),
        test_config(h._dir.path()).session_project_dir(&stored_cwd(&work)),
        "当前目录切换不改数据目录"
    );

    let next = directory(&h, "next");
    h.session.change_cwd(&"s".into(), next.clone()).unwrap();
    assert_eq!(
        h.session.get_session_cwd(&"s".into()).unwrap(),
        next,
        "cd 把真实目录切到新目录"
    );
    assert_eq!(real(&h), next, "cd 把真实目录切到新目录");
}

/// 会话数据目录是 `session_project_dir/{session_id}`：它就是转录与子代理目录所在的项目目录下的
/// 会话目录，`cd` 之后跟着新目录走。
#[tokio::test]
async fn session_data_dir_is_the_session_directory_under_the_project() {
    let h = harness();
    let work = directory(&h, "work");
    create_in(&h, "s", &work).await;
    let project_dir = h.session.config().session_project_dir(&stored_cwd(&work));
    assert_eq!(
        h.session.get_session_data_dir(&"s".into()).unwrap(),
        project_dir.join("s"),
        "数据目录应是当前工作目录对应项目目录下的会话目录"
    );
    let next = directory(&h, "next");
    h.session.change_cwd(&"s".into(), next.clone()).unwrap();
    assert_eq!(
        h.session.get_session_data_dir(&"s".into()).unwrap(),
        h.session.config().session_project_dir(&next).join("s"),
        "cd 之后数据目录跟着当前工作目录走"
    );
    // 创建时的工作目录不随 `cd` 改变，因此两者的项目目录现在不同。
    assert_eq!(
        h.session.get_create_cwd(&"s".into()).unwrap(),
        stored_cwd(&work),
        "创建时的工作目录保持不变"
    );
}

/// 数据目录只认 `session_project_dir`：当前工作目录被临时切到别处（worktree 形态）时数据目录不动。
#[tokio::test]
async fn session_data_dir_ignores_the_current_working_directory() {
    let h = harness();
    let data = directory(&h, "data");
    create_in(&h, "s", &data).await;
    let run = directory(&h, "run");
    h.session
        .change_current_cwd(&"s".into(), run.clone())
        .unwrap();
    assert_eq!(h.session.get_cwd(&"s".into()).unwrap(), run);
    assert_eq!(
        h.session.get_session_data_dir(&"s".into()).unwrap(),
        h.session
            .config()
            .session_project_dir(&stored_cwd(&data))
            .join("s"),
        "worktree 的临时切换不改会话数据目录"
    );
}

/// 未登记的会话没有数据目录。
#[tokio::test]
async fn session_data_dir_of_an_unregistered_session_is_not_found() {
    let h = harness();
    assert!(matches!(
        h.session.get_session_data_dir(&"ghost".into()),
        Err(SessionError::NotFound)
    ));
}

/// 手工登记的「只有标识、没有目录」条目：读取链路按设计缺省规则回退 process.cwd()，
/// 工作区标识只如实读出、不用于反查目录。
#[tokio::test]
async fn a_workspace_with_only_an_id_falls_back_to_the_process_cwd() {
    let h = harness();
    let sid = SessionId::from("ws");
    h.session.write_registry().unwrap().insert(SessionEntry {
        context: SessionContext {
            session_id: sid.clone(),
            workspace: SessionDirectory {
                id: Some(WorkspaceId::from("team-a")),
                cwd: None,
            },
            original_cwd: PathBuf::new(),
            session_cwd: PathBuf::new(),
            session_project_dir: PathBuf::new(),
            parent_session_id: None,
        },
        log: ViewLog::new(std::env::temp_dir().join("codeagent-test-swap"), 0),
        summary: None,
        generation: 1,
        created_at_ms: 0,
        permission_mode: PermissionMode::Default,
        disable_persistence: true,
        parent_type: None,
        disposed: false,
        write_lock: Arc::default(),
    });
    let process_cwd = resolve_cwd(None).unwrap();
    let workspace = h.session.get_workspace(&sid).unwrap();
    assert_eq!(workspace.id, Some(WorkspaceId::from("team-a")));
    assert_eq!(
        workspace.cwd, None,
        "get_workspace 只如实读出登记值，不按标识反查目录"
    );
    assert_eq!(
        h.session.get_workspace_id(&sid).unwrap(),
        Some(WorkspaceId::from("team-a"))
    );
    // 依据 AR-SE-10：登记目录缺席时回退 process.cwd()。
    assert_eq!(h.session.get_cwd(&sid).unwrap(), process_cwd);
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), process_cwd);
    assert_eq!(
        h.session.get_session_data_dir(&sid).unwrap(),
        h.session
            .config()
            .session_project_dir(&process_cwd)
            .join("ws")
    );
    assert_eq!(
        h.session.change_cwd(&sid, PathBuf::from("/next")).unwrap(),
        process_cwd,
        "变更前的旧值同样回退 process.cwd()"
    );
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/next"));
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
    let handle = h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(Path::new("/proj"))
    );
    assert_eq!(
        handle.context.workspace.id,
        Some(WorkspaceId::from("team-a"))
    );
    assert_eq!(handle.context.original_cwd, Path::new("/proj"));
    // 恢复的会话：项目目录取转录记录目录（重启后与 `cd` 目标目录的差异是已知边界）。
    assert_eq!(
        handle.context.session_project_dir,
        h.session.config().session_project_dir(Path::new("/proj"))
    );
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
        .open_session(&sid, Some(PathBuf::from("/override")), None)
        .await
        .unwrap();
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/override"));
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), Path::new("/proj"));
}

/// 读取形态的 cwd 元数据事实（`MetadataChanged`）：链字段抬到顶层。
fn cwd_metadata_on_disk(
    session_id: &SessionId,
    plugin_name: &str,
    directory: &str,
    deleted: bool,
) -> Value {
    serde_json::json!({
        "type": "attachment",
        "subtype": "metadata-change/cwd",
        "isMute": true,
        "session_id": session_id.as_str(),
        "plugin_name": plugin_name,
        "name": "cwd",
        "value": directory,
        "deleted": deleted,
        "source": "set",
        "metadata_projection_revision": 1,
    })
}

/// 重新打开会话时当前目录取最后一次 cwd 元数据事实，创建目录仍是 init 记录。
#[tokio::test]
async fn open_restores_the_current_directory_from_the_last_cwd_metadata_fact() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, "/proj", None),
            cwd_metadata_on_disk(&sid, "session-meta-cwd", "/first", false),
            cwd_metadata_on_disk(&sid, "session-meta-cwd", "/last", false),
        ],
    );
    let handle = h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(Path::new("/last"))
    );
    assert_eq!(handle.context.original_cwd, Path::new("/proj"));
    assert_eq!(
        handle.context.session_cwd,
        Path::new("/last"),
        "真实工作目录取最后一次 cwd 事实，之后 worktree 进出不影响它"
    );
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/last"));
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), Path::new("/proj"));
    // 数据目录按磁盘事实推导：`cd` 把握手与会话目录迁到 `/last` 的项目目录。
    let project_dir = h.session.config().session_project_dir(Path::new("/last"));
    assert_eq!(handle.context.session_project_dir, project_dir);
    assert_eq!(
        h.session.get_session_data_dir(&sid).unwrap(),
        project_dir.join("restored")
    );
}

/// 旧 `system/metadata_changed` 形态不再被恢复链路识别。
#[tokio::test]
async fn open_ignores_legacy_system_cwd_metadata_fact() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, "/proj", None),
            serde_json::json!({
                "type": "system",
                "subtype": "metadata_changed",
                "session_id": sid.as_str(),
                "plugin_name": "session-meta-cwd",
                "name": "cwd",
                "value": "/old",
                "deleted": false,
                "source": "set",
            }),
        ],
    );
    let handle = h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(Path::new("/proj"))
    );
}

/// 打开会话时的覆写只改当前目录：数据目录仍按 cwd 元数据事实（磁盘实际位置）推导。
#[tokio::test]
async fn open_with_a_cwd_override_keeps_the_data_directory_on_the_cwd_fact() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, "/proj", None),
            cwd_metadata_on_disk(&sid, "session-meta-cwd", "/disk", false),
        ],
    );
    let handle = h
        .session
        .open_session(&sid, Some(PathBuf::from("/override")), None)
        .await
        .unwrap();
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/override"));
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), Path::new("/proj"));
    assert_eq!(
        handle.context.session_project_dir,
        h.session.config().session_project_dir(Path::new("/disk"))
    );
}

/// 最后一条 cwd 事实是删除时，当前目录回退 init 记录。
#[tokio::test]
async fn open_falls_back_to_the_init_directory_when_the_cwd_fact_is_removed() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, "/proj", None),
            cwd_metadata_on_disk(&sid, "session-meta-cwd", "/first", false),
            cwd_metadata_on_disk(&sid, "session-meta-cwd", "/first", true),
        ],
    );
    h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/proj"));
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), Path::new("/proj"));
    assert_eq!(
        h.session.get_session_data_dir(&sid).unwrap(),
        h.session
            .config()
            .session_project_dir(Path::new("/proj"))
            .join("restored")
    );
}

/// 其他写入方的同名 `cwd` 不是会话工作目录：恢复只认 `session-meta-cwd` 的事实。
#[tokio::test]
async fn open_ignores_a_cwd_fact_from_another_plugin() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, "/proj", None),
            cwd_metadata_on_disk(&sid, "other-plugin", "/elsewhere", false),
        ],
    );
    h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/proj"));
}

/// 转录只记录工作区标识、没有任何目录：按设计缺省规则回退 process.cwd()，标识只恢复不定位。
#[tokio::test]
async fn open_restores_a_workspace_id_without_a_recorded_cwd() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![init_on_disk(&sid, "", Some(&WorkspaceId::from("team-a")))],
    );
    let handle = h.session.open_session(&sid, None, None).await.unwrap();
    let process_cwd = resolve_cwd(None).unwrap();
    assert_eq!(
        handle.context.workspace.id,
        Some(WorkspaceId::from("team-a"))
    );
    // 依据 AR-SE-10：创建目录与当前目录都回退 process.cwd()，项目目录由它推导。
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(process_cwd.as_path())
    );
    assert_eq!(handle.context.original_cwd, process_cwd);
    assert_eq!(
        handle.context.session_project_dir,
        h.session.config().session_project_dir(&process_cwd)
    );
    assert!(h.sink.events.lock().unwrap().iter().any(|event| matches!(
        event,
        crate::support::RecordedEvent::StateRestored(session_id, payload)
            if session_id == &sid && payload.cwd == process_cwd
    )));
    assert_eq!(h.session.get_cwd(&sid).unwrap(), process_cwd);
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), process_cwd);
}

/// 以读取形态种一个挂在 `parent` 下的子代理会话：init 条目记录父会话，后端登记父子关系
/// （模拟转录落在父会话目录的 `subagents/` 下）。
fn seed_sub_session(h: &Harness, child: &SessionId, parent: &SessionId) {
    let mut init = init_on_disk(child, "/proj", None);
    init["message"]["parentSessionId"] = serde_json::Value::String(parent.as_str().to_owned());
    h.backend.seed(
        child,
        vec![
            init,
            serde_json::json!({
                "type": "user",
                "uuid": "child-1",
                "timestamp": "2026-12-01T00:00:01.000Z",
                "cwd": "/proj",
                "message": {"id": "child-msg", "role": "user", "content": [{"type": "text", "text": "child"}]},
            }),
        ],
    );
    h.backend.set_parent(child, parent);
}

/// 父会话断言命中：只在 `{父会话目录}/subagents/` 下定位，恢复出的父会话取 init 记录。
#[tokio::test]
async fn open_with_a_parent_assertion_reads_the_child_under_its_parent() {
    let h = harness();
    let parent = SessionId::from("parent");
    let child = SessionId::from("child");
    h.backend
        .seed(&parent, vec![init_on_disk(&parent, "/proj", None)]);
    seed_sub_session(&h, &child, &parent);

    let handle = h
        .session
        .open_session(&child, None, Some(&parent))
        .await
        .unwrap();
    assert_eq!(handle.context.parent_session_id.as_ref(), Some(&parent));
    let view = h.session.get_session_messages(&child, None).unwrap();
    assert_eq!(view.messages.len(), 1);
}

/// 父会话对不上：路径证明这条会话不挂在断言给出的父会话下，按不存在处理且不登记注册表。
#[tokio::test]
async fn open_with_a_mismatched_parent_assertion_is_not_found() {
    let h = harness();
    let parent = SessionId::from("parent");
    let other = SessionId::from("other");
    let child = SessionId::from("child");
    for session in [&parent, &other] {
        h.backend
            .seed(session, vec![init_on_disk(session, "/proj", None)]);
    }
    seed_sub_session(&h, &child, &parent);

    assert!(matches!(
        h.session.open_session(&child, None, Some(&other)).await,
        Err(SessionError::NotFound)
    ));
    assert_eq!(
        h.session.active_session_count(),
        0,
        "失败的打开不登记注册表"
    );
}

/// 不给断言时保持既有行为：按会话 ID 两级定位仍能恢复子代理会话。
#[tokio::test]
async fn open_without_a_parent_assertion_still_locates_the_child() {
    let h = harness();
    let parent = SessionId::from("parent");
    let child = SessionId::from("child");
    h.backend
        .seed(&parent, vec![init_on_disk(&parent, "/proj", None)]);
    seed_sub_session(&h, &child, &parent);

    let handle = h.session.open_session(&child, None, None).await.unwrap();
    assert_eq!(handle.context.parent_session_id.as_ref(), Some(&parent));
}

/// 主目录展开：只有整段 `~` 是主目录；`~user` 与 8.3 短名只是普通名字。
#[test]
fn expand_home_only_expands_a_leading_tilde_component() {
    let home = if cfg!(windows) {
        Path::new(r"C:\Users\dev")
    } else {
        Path::new("/home/dev")
    };
    assert_eq!(expand_home(PathBuf::from("~"), Some(home)).unwrap(), home);
    assert_eq!(
        expand_home(PathBuf::from("~/work"), Some(home)).unwrap(),
        home.join("work")
    );
    assert_eq!(
        expand_home(PathBuf::from("~other/work"), Some(home)).unwrap(),
        PathBuf::from("~other/work")
    );
    assert_eq!(
        expand_home(PathBuf::from("PROGRA~1"), Some(home)).unwrap(),
        PathBuf::from("PROGRA~1")
    );
    assert_eq!(
        expand_home(PathBuf::from("plain"), Some(home)).unwrap(),
        PathBuf::from("plain")
    );
}

/// 拿不到可用的主目录时，`~/…` 不能悄悄当成相对目录名。
#[test]
fn expand_home_without_a_usable_home_directory_is_rejected() {
    for home in [None, Some(Path::new("relative-home"))] {
        assert!(matches!(
            expand_home(PathBuf::from("~/work"), home),
            Err(SessionError::InvalidInput(_))
        ));
    }
}

/// `.`、`..` 与符号链接都解析成真实路径，结果与插件存储时的写法一致。
#[test]
fn resolved_directory_follows_dot_dot_and_symbolic_links() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let expected = simplify_verbatim(&work.canonicalize().unwrap());
    assert_eq!(resolved_directory(&work).unwrap(), expected);
    assert_eq!(
        resolved_directory(&work.join(".").join("..").join("work")).unwrap(),
        expected
    );
    #[cfg(unix)]
    {
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&work, &link).unwrap();
        assert_eq!(resolved_directory(&link).unwrap(), expected);
    }
}

/// 没有给目录时取当前目录，相对写法同样按当前目录展开。
#[test]
fn resolve_cwd_resolves_the_current_directory_when_none_is_given() {
    let expected = simplify_verbatim(&std::env::current_dir().unwrap().canonicalize().unwrap());
    assert_eq!(resolve_cwd(None).unwrap(), expected);
    assert_eq!(resolve_cwd(Some(PathBuf::from("."))).unwrap(), expected);
}

/// 空路径、不存在的路径、文件与盘符相对写法都拒绝：前两者不存在，第三个不是目录，最后一个
/// 依赖逐盘当前目录、无法解释成稳定的绝对路径。
#[test]
fn resolve_cwd_rejects_input_that_is_not_an_existing_directory() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        resolve_cwd(Some(PathBuf::new())),
        Err(SessionError::InvalidInput(_))
    ));
    assert!(matches!(
        resolve_cwd(Some(dir.path().join("missing"))),
        Err(SessionError::InvalidInput(_))
    ));
    let file = dir.path().join("file.txt");
    std::fs::write(&file, b"x").unwrap();
    assert!(matches!(
        resolve_cwd(Some(file)),
        Err(SessionError::InvalidInput(_))
    ));
    #[cfg(windows)]
    assert!(matches!(
        resolve_cwd(Some(PathBuf::from("C:foo"))),
        Err(SessionError::InvalidInput(_))
    ));
}

/// 磁盘上已有转录的同 ID 不能当新会话创建：否则 init 会追加到既有转录末尾，旧消息与旧元数据
/// 一起被沿用，既不幂等也没报错。
#[tokio::test]
async fn create_rejects_an_id_that_already_holds_a_transcript() {
    let h = harness();
    let id = SessionId::from("existing");
    h.backend.seed(&id, vec![init_on_disk(&id, "/proj", None)]);
    let cwd = directory(&h, "proj");

    let result = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some(id.clone()),
            cwd: Some(cwd),
            ..Default::default()
        })
        .await;

    assert!(matches!(
        result,
        Err(SessionError::InvalidInput(reason)) if reason == "session already registered"
    ));
    assert_eq!(
        h.session.active_session_count(),
        0,
        "拒绝时不得留下任何登记"
    );
}

/// `dispose_session_id` 等于请求 ID 是「销毁旧会话并复用 ID」的切换场景：存在性判定豁免本次
/// 创建，旧转录被销毁后新会话照常建立。
#[tokio::test]
async fn create_reuses_an_id_that_is_being_disposed() {
    let h = harness();
    let id = SessionId::from("switch");
    h.backend.seed(&id, vec![init_on_disk(&id, "/proj", None)]);
    let cwd = directory(&h, "proj");

    let handle = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some(id.clone()),
            cwd: Some(cwd),
            dispose_session_id: Some(id.clone()),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(handle.context.session_id, id);
}

/// 活跃 /message 快照持有已封存 mmap 段时关闭会话：不能误删段文件；快照释放后清理实例目录。
#[tokio::test]
async fn snapshot_stream_survives_close_and_cleans_swap_after_release() {
    let h = harness();
    let work = directory(&h, "work");
    let handle = create_in(&h, "stream-close", &work).await;
    let sid = handle.context.session_id.clone();
    let big = user_message("big", &"x".repeat(9 * 1024 * 1024));
    h.session.append_message(&sid, big, None).await.unwrap();
    let snapshot = h.session.message_stream_snapshot(&sid, None).await.unwrap();
    let big_slot = snapshot
        .slots()
        .iter()
        .copied()
        .find(|&slot| snapshot.load(slot).unwrap().head().id.0 == "big")
        .expect("snapshot contains the big message");
    let swap_base = h._dir.path().join("swap").join(sid.as_str());
    assert!(swap_base.exists(), "打开后应有 swap 实例目录");
    h.session.close_session(&sid, None).await.unwrap();
    assert_eq!(
        snapshot.load(big_slot).unwrap().head().id.0,
        "big",
        "活跃快照仍可读取已封存段"
    );
    drop(snapshot);
    assert!(
        !swap_base.exists(),
        "最后一个快照释放后应清理 swap 实例目录与会话基目录"
    );
}
