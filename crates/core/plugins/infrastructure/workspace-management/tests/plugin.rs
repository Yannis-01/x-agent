//! 主集成套件：通过真实生命周期验证 Workspace 服务的登记与查询、事件驱动的关联维护、
//! 后台对账，以及代次退役。

mod support;

use codeagent_plugin_workspace_management::{WorkspaceError, WorkspaceService};
use context_management_contracts::EventEnvelope;
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::service::{
    SessionCreatedEvent, SessionDeletedEvent, SessionStateRestoredEvent,
};
use context_management_contracts::session::session::{
    SessionCreatedPayload, SessionDeletedPayload, SessionRestoreSource, SessionStateRestoredPayload,
};
use context_management_contracts::session::session_meta_cwd::{
    CwdChangeKind, SessionCwdChangePayload,
};
use core_wire::requests::workspace::{WorkspaceCreateRequest, WorkspacesCreateBody};
use std::{collections::BTreeMap, sync::Arc};
use support::{FakeSessions, wait_for};

/// 测试用统一外层：会话标识写在 `session_id`，业务属性不再带会话。
fn session_envelope<P>(session: &str, properties: P) -> EventEnvelope<P> {
    EventEnvelope::new(
        "00000000-0000-7000-8000-000000000000",
        "test",
        "1970-01-01T00:00:00.000Z",
        properties,
    )
    .with_session_id(session)
}

fn created(session: &str, cwd: &std::path::Path) -> EventEnvelope<SessionCreatedPayload> {
    session_envelope(
        session,
        SessionCreatedPayload {
            cwd: cwd.to_path_buf(),
            params: BTreeMap::new(),
            parent_session_id: None,
            parent_type: Default::default(),
        },
    )
}

fn restored(session: &str, cwd: &std::path::Path) -> EventEnvelope<SessionStateRestoredPayload> {
    session_envelope(
        session,
        SessionStateRestoredPayload {
            source: SessionRestoreSource::Open,
            cwd: cwd.to_path_buf(),
            created_at: None,
            parent_session_id: None,
            parent_type: None,
        },
    )
}

fn cwd_changed(
    session: &str,
    previous: &std::path::Path,
    directory: &std::path::Path,
) -> EventEnvelope<SessionCwdChangePayload> {
    cwd_changed_with_kind(
        session,
        previous,
        directory,
        CwdChangeKind::SessionDirectory,
    )
}

fn cwd_changed_with_kind(
    session: &str,
    previous: &std::path::Path,
    directory: &std::path::Path,
    kind: CwdChangeKind,
) -> EventEnvelope<SessionCwdChangePayload> {
    session_envelope(
        session,
        SessionCwdChangePayload {
            kind,
            previous_directory: previous.to_path_buf(),
            directory: directory.to_path_buf(),
            trusted: true,
        },
    )
}

fn harness_missing() -> std::path::PathBuf {
    std::path::PathBuf::from("missing-directory-for-lookup")
}

fn request(cwd: impl AsRef<std::path::Path>) -> WorkspacesCreateBody {
    let cwd = cwd.as_ref();
    WorkspaceCreateRequest {
        cwd: cwd.to_string_lossy().into_owned(),
        additional_roots: None,
        env: None,
        permission_policy: None,
        additional_properties: BTreeMap::new(),
    }
}

/// SDV for typed service discovery, directory identity, and retirement.
/// # Brief
/// Register two directories through the service, query them by id and by path, then retire the
/// plugin generation.
#[tokio::test]
async fn a_consumer_registers_and_queries_workspaces_through_the_service() {
    let harness = support::start().await;
    let activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let service = support::service(&harness).await;
    let first = support::directory(&harness, "first");
    let second = support::directory(&harness, "second");

    let first_directory = first.clone();
    let created = service
        .call_async(|service, _| async move {
            service.create_workspace(&request(first_directory)).await
        })
        .await
        .expect("service reachable")
        .expect("workspace registered");
    assert_eq!(created.id, "ws_1");
    assert_eq!(created.created_at, created.updated_at);
    assert!(created.created_at.ends_with('Z'));
    assert!(created.additional_roots.is_empty());
    assert!(created.env.is_empty());
    assert!(created.permission_policy.is_none());

    // 同一个目录重复登记返回已有的 Workspace。
    let indirect = first.join("child").join("..");
    let again = service
        .call_async(|service, _| async move { service.create_workspace(&request(indirect)).await })
        .await
        .expect("service reachable")
        .expect("workspace registered");
    assert_eq!(again, created);

    let second_directory = second.clone();
    let other = service
        .call_async(|service, _| async move {
            service.create_workspace(&request(second_directory)).await
        })
        .await
        .expect("service reachable")
        .expect("workspace registered");
    assert_eq!(other.id, "ws_2");
    assert_ne!(other.cwd, created.cwd);

    let file = harness.data.path().join("file.txt");
    std::fs::write(&file, "content").expect("write file");
    let missing_directory = harness.data.path().join("missing");
    for invalid in [&file, &missing_directory] {
        let error = service
            .call_async(
                |service, _| async move { service.create_workspace(&request(invalid)).await },
            )
            .await
            .expect("service reachable")
            .expect_err("only existing directories are registered");
        assert_eq!(error, WorkspaceError::NotDirectory);
    }

    let listed = service
        .call_async(|service, _| async move { service.list_workspaces(None).await })
        .await
        .expect("service reachable")
        .expect("workspaces listed");
    assert_eq!(listed.data, vec![created.clone(), other.clone()]);
    assert!(listed.next_cursor.is_none());

    let by_path = service
        .call_async(
            |service, _| async move { service.get_workspace_by_path(first.join(".")).await },
        )
        .await
        .expect("service reachable")
        .expect("lookup by path");
    assert_eq!(by_path, Some(created.clone()));
    // 查询不存在的目录视为未登记，而不是报错。
    let missing = service
        .call_async(
            |service, _| async move { service.get_workspace_by_path(harness_missing()).await },
        )
        .await
        .expect("service reachable")
        .expect("lookup by path");
    assert_eq!(missing, None);

    let other_id = other.id.clone();
    let path = service
        .call_async(|service, _| async move { service.get_workspace_path(&other_id).await })
        .await
        .expect("service reachable")
        .expect("lookup by id");
    assert_eq!(
        path.as_deref().and_then(std::path::Path::file_name),
        Some(std::ffi::OsStr::new("second"))
    );

    // 标识不存在和标识格式不正确是两种错误。
    let absent = service
        .call_async(|service, _| async move { service.get_workspace("ws_9").await })
        .await
        .expect("service reachable");
    assert_eq!(absent, Err(WorkspaceError::NotFound));
    let malformed = service
        .call_async(|service, _| async move { service.get_workspace("not-an-id").await })
        .await
        .expect("service reachable");
    assert_eq!(malformed, Err(WorkspaceError::InvalidId));

    // 删除只移除登记，本地目录保持不变。
    let removed_id = other.id.clone();
    let removed = service
        .call_async(|service, _| async move { service.delete_workspace(&removed_id).await })
        .await
        .expect("service reachable");
    assert_eq!(removed, Ok(()));
    assert!(second.is_dir());
    let repeated = service
        .call_async(|service, _| async move { service.delete_workspace("ws_2").await })
        .await
        .expect("service reachable");
    assert_eq!(repeated, Err(WorkspaceError::NotFound));

    // 退役后服务不再接纳调用。
    activation.deactivate().await.expect("plugin retired");
    let retired = service
        .call_async(|service, _| async move { service.list_workspaces(None).await })
        .await;
    assert!(
        matches!(retired, Ok(Err(WorkspaceError::Unavailable)) | Err(_)),
        "retired service must refuse calls"
    );
}

/// 另一个插件的替身：像普通消费方一样声明对 Workspace 服务的依赖，并通过服务引用调用。
struct ConsumerPlugin {
    result: Arc<std::sync::Mutex<Option<Result<String, WorkspaceError>>>>,
}

impl cordis_plugin_sdk::Plugin for ConsumerPlugin {
    type Config = std::path::PathBuf;
    type Input = std::path::PathBuf;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.workspace.consumer"
    }

    fn prepare(&self, directory: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(directory)
    }

    fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none().require::<WorkspaceService>()
    }

    async fn apply(
        &self,
        ctx: cordis_plugin_sdk::PluginRunContext,
        directory: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let workspaces = ctx
            .get::<WorkspaceService>()
            .map_err(std::io::Error::other)?;
        let result = workspaces
            .call_async(move |workspaces, _| async move {
                let created = workspaces.create_workspace(&request(directory)).await?;
                let listed = workspaces.list_workspaces(None).await?;
                let read = workspaces.get_workspace(&created.id).await?;
                Ok::<_, WorkspaceError>(format!(
                    "{}|{}|{}",
                    created.id,
                    listed.data.len(),
                    read == created
                ))
            })
            .await
            .map_err(|_| WorkspaceError::Unavailable)
            .and_then(|result| result);
        *self.result.lock().expect("result lock") = Some(result);
        Ok(())
    }
}

/// SDV for in-process consumers.
/// # Brief
/// Mount a second plugin that declares the Workspace service as a dependency and calls the three
/// protocol methods through the service reference it resolves.
#[tokio::test]
async fn another_plugin_calls_the_workspace_protocol_through_the_service() {
    let harness = support::start().await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let result = Arc::new(std::sync::Mutex::new(None));
    let consumer = harness
        .runtime
        .context()
        .plugin(
            ConsumerPlugin {
                result: Arc::clone(&result),
            },
            support::directory(&harness, "shared"),
        )
        .await
        .expect("consumer plugin");
    consumer.ready().await.expect("consumer ready");
    let outcome = result
        .lock()
        .expect("result lock")
        .clone()
        .expect("consumer finished")
        .expect("service call");
    assert_eq!(outcome, "ws_1|1|true");
}
/// SDV for event-driven association.
/// # Brief
/// Publish session events and verify that associations follow session creation, directory changes
/// and deletion, and that restoring a session leaves associations untouched.
#[tokio::test]
async fn session_events_maintain_associations() {
    let harness = support::start().await;
    let sessions = Arc::new(FakeSessions::default());
    let _activation = harness.mount(Arc::clone(&sessions)).await;
    let service = support::service(&harness).await;
    let context = harness.runtime.context();
    let a = support::directory(&harness, "a");
    let b = support::directory(&harness, "b");

    for (session, directory) in [("session-1", &a), ("session-2", &a), ("session-3", &b)] {
        context
            .emit::<SessionCreatedEvent>(created(session, directory))
            .expect("event dispatched");
    }
    // 工作目录不存在的会话无法关联，也不产生 Workspace。
    context
        .emit::<SessionCreatedEvent>(created("session-4", &harness.data.path().join("missing")))
        .expect("event dispatched");

    let ids = |workspace: &'static str| {
        let service = service.clone();
        async move {
            service
                .call_async(move |service, _| async move { service.list_sessions(workspace).await })
                .await
                .expect("service reachable")
                .expect("sessions listed")
        }
    };
    // 事件异步处理：等到两个 Workspace 的关联都建立后再断言。
    wait_for(|| async { ids("ws_1").await.len() == 2 && ids("ws_2").await.len() == 1 }).await;
    let workspaces = service
        .call_async(|service, _| async move { service.list_workspaces(None).await })
        .await
        .expect("service reachable")
        .expect("workspaces listed");
    assert_eq!(
        workspaces.data.len(),
        2,
        "sessions without a directory register nothing"
    );

    // 重复投递不产生重复记录。
    context
        .emit::<SessionCreatedEvent>(created("session-2", &a))
        .expect("event dispatched");
    assert_eq!(ids("ws_1").await.len(), 2);

    // `cd` 换绑：会话改关联到新目录对应的 Workspace，旧 Workspace 的登记保留。
    context
        .emit::<SessionCwdChangeEvent>(cwd_changed("session-2", &a, &b))
        .expect("event dispatched");
    wait_for(|| async { ids("ws_1").await.len() == 1 && ids("ws_2").await.len() == 2 }).await;
    let moved = service
        .call_async(|service, _| async move { service.list_sessions("ws_2").await })
        .await
        .expect("service reachable")
        .expect("sessions listed");
    assert!(moved.iter().any(|id| id.as_str() == "session-2"));

    // Worktree 临时切换运行时目录不改变会话的 Workspace 归属：不换绑、不登记临时目录。
    let worktree = support::directory(&harness, "worktree");
    context
        .emit::<SessionCwdChangeEvent>(cwd_changed_with_kind(
            "session-2",
            &b,
            &worktree,
            CwdChangeKind::RuntimeDirectory,
        ))
        .expect("event dispatched");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(ids("ws_1").await.len(), 1);
    assert_eq!(ids("ws_2").await.len(), 2);
    let workspaces = service
        .call_async(|service, _| async move { service.list_workspaces(None).await })
        .await
        .expect("service reachable")
        .expect("workspaces listed");
    assert_eq!(workspaces.data.len(), 2, "运行时目录不登记新 Workspace");

    // 会话恢复不改变关联：已关联的会话保持原样，未关联的会话不会因为恢复而被关联。
    let before = ids("ws_1").await;
    context
        .emit::<SessionStateRestoredEvent>(restored("session-1", &b))
        .expect("event dispatched");
    context
        .emit::<SessionStateRestoredEvent>(restored("session-5", &b))
        .expect("event dispatched");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(ids("ws_1").await, before);
    assert_eq!(ids("ws_2").await.len(), 2);

    // 永久删除只移除关联，Workspace 登记保留。
    context
        .parallel::<SessionDeletedEvent>(session_envelope(
            "session-3",
            SessionDeletedPayload {
                parent_session_id: None,
                parent_type: None,
            },
        ))
        .await
        .expect("event dispatched");
    assert_eq!(ids("ws_2").await.len(), 1);
    assert!(
        ids("ws_2")
            .await
            .iter()
            .any(|id| id.as_str() == "session-2")
    );
    let after_delete = service
        .call_async(|service, _| async move { service.list_workspaces(None).await })
        .await
        .expect("service reachable")
        .expect("workspaces listed");
    assert_eq!(after_delete.data.len(), 2);

    // 删除 Workspace 移除它的全部关联，会话之后恢复也不会重新关联。
    let deleted_id = "ws_2";
    service
        .call_async(|service, _| async move { service.delete_workspace(deleted_id).await })
        .await
        .expect("service reachable")
        .expect("workspace deleted");
    assert!(ids("ws_2").await.is_empty());
    context
        .emit::<SessionStateRestoredEvent>(restored("session-1", &b))
        .expect("event dispatched");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(ids("ws_2").await.is_empty());
}

/// SDV for persistence and background reconciliation.
/// # Brief
/// Retire the plugin, change the session list while it is absent, remount it, and verify that the
/// background pass repairs the associations.
#[tokio::test]
async fn remount_keeps_registrations_and_reconciles_in_the_background() {
    let harness = support::start().await;
    let sessions = Arc::new(FakeSessions::default());
    let first_generation = harness.mount(Arc::clone(&sessions)).await;
    let a = support::directory(&harness, "a");
    let b = support::directory(&harness, "b");
    let context = harness.runtime.context();
    context
        .emit::<SessionCreatedEvent>(created("session-1", &a))
        .expect("event dispatched");
    context
        .emit::<SessionCreatedEvent>(created("session-2", &b))
        .expect("event dispatched");
    let service = support::service(&harness).await;
    wait_for(|| async {
        service
            .call_async(|service, _| async move { service.list_sessions("ws_1").await })
            .await
            .expect("service reachable")
            .expect("sessions listed")
            .len()
            == 1
    })
    .await;
    first_generation.deactivate().await.expect("plugin retired");

    // 插件未挂载期间：会话 2 被删除，会话 3 新出现。
    sessions.remove("session-2");
    sessions.insert("session-3", &a);
    let _second_generation = harness.mount(Arc::clone(&sessions)).await;
    let service = support::service(&harness).await;
    let listed = service
        .call_async(|service, _| async move { service.list_workspaces(None).await })
        .await
        .expect("service reachable")
        .expect("workspaces listed");
    assert_eq!(
        listed
            .data
            .iter()
            .map(|workspace| workspace.id.as_str())
            .collect::<Vec<_>>(),
        ["ws_1", "ws_2"],
        "registrations survive remounts"
    );
    let sessions_of = |workspace: &'static str| {
        let service = service.clone();
        async move {
            service
                .call_async(move |service, _| async move { service.list_sessions(workspace).await })
                .await
                .expect("service reachable")
                .expect("sessions listed")
        }
    };
    wait_for(|| async { sessions_of("ws_1").await.len() == 2 }).await;
    wait_for(|| async { sessions_of("ws_2").await.is_empty() }).await;

    // 删除后的序号不复用。
    service
        .call_async(|service, _| async move { service.delete_workspace("ws_2").await })
        .await
        .expect("service reachable")
        .expect("workspace deleted");
    let c = support::directory(&harness, "c");
    let next = service
        .call_async(|service, _| async move { service.create_workspace(&request(c)).await })
        .await
        .expect("service reachable")
        .expect("workspace registered");
    assert_eq!(next.id, "ws_3");
}

/// SDV for concurrent registration.
/// # Brief
/// Register the same directory and eight distinct directories concurrently; identities stay unique
/// and sequential.
#[tokio::test]
async fn concurrent_registration_keeps_one_workspace_per_directory() {
    let harness = support::start().await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let service = support::service(&harness).await;
    let shared = support::directory(&harness, "shared");

    let (left_directory, right_directory) = (shared.clone(), shared.clone());
    let (left, right) = tokio::join!(
        service.call_async(|service, _| async move {
            service.create_workspace(&request(left_directory)).await
        }),
        service.call_async(|service, _| async move {
            service.create_workspace(&request(right_directory)).await
        }),
    );
    let left = left.expect("service reachable").expect("registered");
    let right = right.expect("service reachable").expect("registered");
    assert_eq!(left, right);

    let mut pending = Vec::new();
    for index in 0..8 {
        let directory = support::directory(&harness, &format!("distinct-{index}"));
        pending.push(service.call_async(|service, _| async move {
            service.create_workspace(&request(directory)).await
        }));
    }
    let mut ids = Vec::new();
    for result in pending {
        ids.push(
            result
                .await
                .expect("service reachable")
                .expect("registered")
                .id
                .clone(),
        );
    }
    ids.sort_unstable();
    assert_eq!(ids, (2..=9).map(|n| format!("ws_{n}")).collect::<Vec<_>>());
}

/// SDV for trust through the service.
/// # Brief
/// Read and set trust for a directory through the service, and confirm that the workspace id
/// variants resolve the registered directory.
#[tokio::test]
async fn trust_is_available_to_other_plugins_through_the_service() {
    let harness = support::start().await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let service = support::service(&harness).await;
    let project = support::directory(&harness, "project");
    std::fs::create_dir(project.join(".git")).expect("repository marker");
    std::fs::create_dir(project.join(".cac")).expect("project settings directory");
    std::fs::write(
        project.join(".cac/settings.json"),
        r#"{"apiKeyHelper": "/bin/helper"}"#,
    )
    .expect("write settings");
    let child = project.join("child");
    std::fs::create_dir(&child).expect("child directory");

    let child_dir = child.clone();
    let before = service
        .call_async(move |service, _| async move {
            let state = service.get_trust(&child_dir).await?;
            Ok::<_, WorkspaceError>((
                state.trusted,
                state.directory,
                state.risks.len(),
                service.is_trusted(&child_dir).await?,
            ))
        })
        .await
        .expect("service reachable")
        .expect("trust query");
    assert_eq!(before, (false, trust_key(&project), 16, false));

    let set = service
        .call_async(move |service, _| async move {
            service
                .set_trust(&child, true)
                .await
                .map(|state| (state.trusted, state.risks.len()))
        })
        .await
        .expect("service reachable")
        .expect("set trust");
    assert_eq!(set, (true, 0));
    let repository_root = project.clone();
    let trusted = service
        .call_async(move |service, _| async move { service.is_trusted(&repository_root).await })
        .await
        .expect("service reachable")
        .expect("trust query");
    assert!(trusted);

    let project_dir = project.clone();
    service
        .call_async(move |service, _| async move {
            service.create_workspace(&request(&project_dir)).await
        })
        .await
        .expect("service reachable")
        .expect("workspace registered");
    let cleared = service
        .call_async(|service, _| async move { service.set_workspace_trust("ws_1", false).await })
        .await
        .expect("service reachable")
        .expect("clear trust");
    assert!(!cleared.trusted);
    let missing = service
        .call_async(|service, _| async move { service.get_workspace_trust("ws_9").await })
        .await
        .expect("service reachable");
    assert_eq!(missing, Err(WorkspaceError::NotFound));
    let missing_directory = harness.data.path().join("missing");
    let invalid = service
        .call_async(move |service, _| async move { service.get_trust(&missing_directory).await })
        .await
        .expect("service reachable");
    assert_eq!(invalid, Err(WorkspaceError::NotDirectory));
}

fn trust_key(directory: &std::path::Path) -> String {
    // Windows 的规范路径带 `\\?\` 前缀，存储时不使用它。
    let canonical = std::fs::canonicalize(directory)
        .expect("canonical directory")
        .to_string_lossy()
        .into_owned();
    canonical
        .strip_prefix(r"\\?\")
        .unwrap_or(&canonical)
        .replace('\\', "/")
}

/// SDV for trust persistence through the settings plugin.
/// # Brief
/// Set trust through the service and confirm the settings plugin wrote `.cac.json`, preserving the
/// fields that other modules own.
#[tokio::test]
async fn trust_is_persisted_by_the_settings_plugin() {
    let harness = support::start_with_global_state(Some(serde_json::json!({
        "theme": "dark",
        "projects": {"other": {"providers": {"x": {}}}}
    })))
    .await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let service = support::service(&harness).await;
    let project = support::directory(&harness, "trusted");
    let key = trust_key(&project);

    let set = service
        .call_async({
            let project = project.clone();
            move |service, _| async move { service.set_trust(&project, true).await }
        })
        .await
        .expect("service reachable")
        .expect("set trust");
    assert!(set.trusted);

    let state_file = harness.data.path().join(".cac.json");
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state_file).expect("read global state")).unwrap();
    assert_eq!(saved["projects"][&key]["hasTrustDialogAccepted"], true);
    // 其他模块写入的字段保持不变。
    assert_eq!(saved["theme"], "dark");
    assert_eq!(
        saved["projects"]["other"]["providers"]["x"],
        serde_json::json!({})
    );

    // 重复设置同一状态不改动文件。
    let before = std::fs::read(&state_file).expect("read global state");
    service
        .call_async(move |service, _| async move { service.set_trust(&project, true).await })
        .await
        .expect("service reachable")
        .expect("set trust");
    assert_eq!(
        std::fs::read(&state_file).expect("read global state"),
        before
    );
}
