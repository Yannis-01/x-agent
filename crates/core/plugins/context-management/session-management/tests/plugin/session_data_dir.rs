//! 会话数据目录的真实回环：真实插件栈（真实 jsonl 转录后端 + 真实会话 + 真实 `cd`）下，
//! `SessionApi::get_session_data_dir` 返回的目录必须就是转录实际落盘的项目目录下的会话目录，
//! 并在 `cd` 把转录迁到新目录之后跟着新工作目录走。

use super::support;
use codeagent_plugin_session_management::codeagent::session::config::sanitize_path;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_cwd::SessionMetaCwdPlugin;
use context_management_contracts::session::service::{SessionMetaCwdService, SessionService};
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::PreparedPlugin;
use core_contracts::SessionId;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 合法的 UUID 形状会话 ID：jsonl 后端按 UUID 校验拼进路径的 ID。
const SESSION: &str = "11111111-1111-4111-8111-111111111111";

/// 在根下建一个真实目录，作为会话的工作目录。
fn directory(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// 等转录落盘：初始化在后台异步执行，写入要经 flush 才到耐久边界，因此反复 flush 直到文件出现。
async fn wait_for_transcript(transcript: &TranscriptService, session_id: &SessionId, path: &Path) {
    for _ in 0_u32..250_u32 {
        let _ = transcript.api.flush(session_id).await;
        if path.is_file() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("转录未落盘：{}", path.display());
}

#[tokio::test]
async fn the_session_data_dir_is_where_the_transcript_lives() {
    let home = tempfile::tempdir().unwrap();
    let work = directory(home.path(), "work");
    let mut stack = support::mount::mount_stack(home.path(), None, None).await;
    // `cd` 由 session-meta-cwd 插件提供，标准栈里不挂它。
    stack.fibers.push(
        stack
            .runtime
            .context()
            .spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    let sessions = stack.service::<SessionService>();
    let transcript = stack.service::<TranscriptService>();
    let session_id = SessionId::from(SESSION);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            cwd: Some(work.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    // 会话文件随第一条消息落盘（create 只登记待落盘的 init）。
    sessions
        .api
        .append_message(&session_id, support::user_message("msg-1", "hello"), None)
        .await
        .unwrap();

    // 数据目录与转录文件同在 `projects/<sanitize(cwd)>` 下：目录名就是会话 ID。
    let project_dir = home.path().join("projects").join(sanitize_path(&work));
    wait_for_transcript(
        &transcript,
        &session_id,
        &project_dir.join(format!("{SESSION}.v2.jsonl")),
    )
    .await;
    assert_eq!(
        sessions.api.get_session_data_dir(&session_id).unwrap(),
        project_dir.join(SESSION)
    );

    // `cd` 把转录迁到新工作目录的项目目录，数据目录跟着走，旧位置不再留转录。
    let next = directory(home.path(), "next");
    stack
        .service::<SessionMetaCwdService>()
        .api
        .set_cwd(&session_id, next.clone(), Some(true))
        .await
        .unwrap();
    let moved_project = home.path().join("projects").join(sanitize_path(&next));
    assert!(
        moved_project.join(format!("{SESSION}.v2.jsonl")).is_file(),
        "cd 之后转录应在新工作目录的项目目录下"
    );
    assert_eq!(
        sessions.api.get_session_data_dir(&session_id).unwrap(),
        moved_project.join(SESSION)
    );
    assert!(
        !project_dir.join(format!("{SESSION}.v2.jsonl")).exists(),
        "旧项目目录下不应再留转录"
    );
}

/// 空会话不落盘：创建之后没有文件；`cd` 只改落点、不建文件；第一条消息把转录建在新目录下。
#[tokio::test]
async fn an_empty_session_writes_no_file_even_after_cd() {
    let home = tempfile::tempdir().unwrap();
    let work = directory(home.path(), "work");
    let mut stack = support::mount::mount_stack(home.path(), None, None).await;
    stack.fibers.push(
        stack
            .runtime
            .context()
            .spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    let sessions = stack.service::<SessionService>();
    let transcript = stack.service::<TranscriptService>();
    let session_id = SessionId::from(SESSION);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            cwd: Some(work.clone()),
            ..Default::default()
        })
        .await
        .unwrap();

    let created_project = home.path().join("projects").join(sanitize_path(&work));
    let created_file = created_project.join(format!("{SESSION}.v2.jsonl"));
    assert!(!created_file.exists(), "创建会话不得写转录文件");

    // `cd` 只更新待落盘的落点：两个项目目录下都不应有文件。
    let next = directory(home.path(), "next");
    stack
        .service::<SessionMetaCwdService>()
        .api
        .set_cwd(&session_id, next.clone(), Some(true))
        .await
        .unwrap();
    let moved_project = home.path().join("projects").join(sanitize_path(&next));
    let moved_file = moved_project.join(format!("{SESSION}.v2.jsonl"));
    assert!(
        !created_file.exists() && !moved_file.exists(),
        "cd 之后仍不应有文件"
    );

    // 第一条消息落盘：转录建在切换后的项目目录下，init 在最前。
    sessions
        .api
        .append_message(&session_id, support::user_message("msg-1", "hello"), None)
        .await
        .unwrap();
    wait_for_transcript(&transcript, &session_id, &moved_file).await;
    assert!(!created_file.exists(), "旧项目目录下不应留文件");
    let first = std::fs::read_to_string(&moved_file).unwrap();
    assert!(
        first.contains("\"subtype\":\"init\""),
        "首条记录应是 init: {first}"
    );
}

/// 删除会话连带清掉会话数据目录：`delete_session` 返回后数据目录与主转录文件都不在。
#[tokio::test]
async fn deleting_a_session_removes_its_data_dir() {
    let home = tempfile::tempdir().unwrap();
    let work = directory(home.path(), "work");
    let stack = support::mount::mount_stack(home.path(), None, None).await;
    let sessions = stack.service::<SessionService>();
    let transcript = stack.service::<TranscriptService>();
    let session_id = SessionId::from(SESSION);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            cwd: Some(work.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    // 会话文件随第一条消息落盘（create 只登记待落盘的 init）。
    sessions
        .api
        .append_message(&session_id, support::user_message("msg-1", "hello"), None)
        .await
        .unwrap();

    let project_dir = home.path().join("projects").join(sanitize_path(&work));
    let transcript_file = project_dir.join(format!("{SESSION}.v2.jsonl"));
    wait_for_transcript(&transcript, &session_id, &transcript_file).await;
    let data_dir = sessions.api.get_session_data_dir(&session_id).unwrap();
    assert_eq!(data_dir, project_dir.join(SESSION));
    // 数据目录里放一份子代理记录：它与目录一起随删除消失。
    let subagents = data_dir.join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    std::fs::write(subagents.join("agent-a.ledger.json"), b"{}").unwrap();

    sessions.api.delete_session(&session_id).await.unwrap();
    assert!(!data_dir.exists(), "删除会话必须连带清掉数据目录");
    assert!(!transcript_file.exists(), "删除会话必须清掉主转录文件");
}

#[tokio::test]
async fn model_routes_use_the_authenticated_owner_and_the_transcript_workspace() {
    use codeagent_plugin_session_management::storage::{SqliteStoragePlugin, SqliteStore};
    use core_contracts::{CallContext, ModelRouteScope};
    use core_runtime_services::{
        http_server::RequestPrincipal,
        llm::{SessionModelRoutes, with_model_route_principal},
    };
    use model_access_contracts::inference::CoreError;

    let home = tempfile::tempdir().unwrap();
    let project = directory(home.path(), "project");
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace(
            "project",
            "owner",
            project.to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    let mut stack = support::mount::mount_stack(home.path(), None, None).await;
    let root = stack.runtime.context();
    stack.fibers.push(
        root.spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store).unwrap())
            .await
            .unwrap(),
    );
    let sessions = root.get::<SessionService>().unwrap();
    let session_id = SessionId::from(SESSION);
    let created_id = session_id.clone();
    sessions
        .call_async(|service, _| async move {
            service
                .api
                .create_session(CreateSessionParams {
                    session_id: Some(created_id),
                    cwd: Some(project.clone()),
                    workspace_id: Some("project".into()),
                    ..Default::default()
                })
                .await
        })
        .await
        .unwrap()
        .unwrap();

    let resolve = |principal: Option<RequestPrincipal>| {
        let root = root.clone();
        let session_id = session_id.clone();
        with_model_route_principal(principal, async move {
            let mut call = CallContext::new(
                "request".into(),
                "trace".into(),
                std::time::Instant::now() + Duration::from_secs(1),
                "internal".into(),
            );
            call.session_id = Some(session_id);
            let routes = SessionModelRoutes::resolve(&root, &mut call)?;
            Ok::<_, CoreError>((routes, call.subject_id, call.workspace_id))
        })
    };

    let (routes, owner, workspace) = resolve(Some(RequestPrincipal::Device {
        owner_id: "owner".into(),
    }))
    .await
    .unwrap();
    assert_eq!(
        routes,
        Some(ModelRouteScope::new("owner", Some("project".into())))
    );
    assert_eq!(owner.as_str(), "owner");
    assert_eq!(workspace.unwrap().as_str(), "project");
    assert!(matches!(
        resolve(Some(RequestPrincipal::Device {
            owner_id: "other".into(),
        }))
        .await,
        Err(CoreError::PermissionDenied)
    ));
    assert!(resolve(None).await.unwrap().0.is_none());
}

/// 无 workspace 标识的目录型会话：`cd` 之后模型路由按当前工作目录匹配新工作区，
/// 不再命中创建目录对应的旧工作区。
#[tokio::test]
async fn model_routes_match_the_current_directory_after_cd() {
    use codeagent_plugin_session_management::storage::{SqliteStoragePlugin, SqliteStore};
    use core_contracts::{CallContext, ModelRouteScope};
    use core_runtime_services::{
        http_server::RequestPrincipal,
        llm::{SessionModelRoutes, with_model_route_principal},
    };

    let home = tempfile::tempdir().unwrap();
    let created = directory(home.path(), "created");
    let moved = directory(home.path(), "moved");
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace(
            "created",
            "owner",
            created.to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    store
        .create_workspace("moved", "owner", moved.to_str().unwrap(), "policy", "now")
        .unwrap();
    let mut stack = support::mount::mount_stack(home.path(), None, None).await;
    let root = stack.runtime.context();
    stack.fibers.push(
        root.spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store).unwrap())
            .await
            .unwrap(),
    );
    let sessions = root.get::<SessionService>().unwrap();
    let session_id = SessionId::from(SESSION);
    let created_id = session_id.clone();
    let created_cwd = created.clone();
    sessions
        .call_async(|service, _| async move {
            service
                .api
                .create_session(CreateSessionParams {
                    session_id: Some(created_id),
                    cwd: Some(created_cwd),
                    ..Default::default()
                })
                .await
        })
        .await
        .unwrap()
        .unwrap();
    let moved_cwd = moved.clone();
    let change_id = session_id.clone();
    sessions
        .call_async(|service, _| async move { service.api.change_cwd(&change_id, moved_cwd) })
        .await
        .unwrap()
        .unwrap();

    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        std::time::Instant::now() + Duration::from_secs(1),
        "internal".into(),
    );
    call.session_id = Some(session_id);
    let routes = with_model_route_principal(
        Some(RequestPrincipal::Device {
            owner_id: "owner".into(),
        }),
        async move { SessionModelRoutes::resolve(&root, &mut call) },
    )
    .await
    .unwrap();
    assert_eq!(
        routes,
        Some(ModelRouteScope::new("owner", Some("moved".into())))
    );
}
