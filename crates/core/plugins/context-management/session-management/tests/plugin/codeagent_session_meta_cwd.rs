//! `session-meta-cwd` 的 Cordis 适配器接线测试：真实运行时里发布 `SessionService` / `TranscriptService`，
//! 挂载 [`SessionMetaCwdPlugin`]，经 `SessionMetaCwdService` 调用 `cd`，断言：
//! - `inject` 声明的依赖被解析、`apply` 把服务发布到当前代次；
//! - `cd` 完成后经 `ctx.emit` 发布 `session-management/session/cwd_change`；
//! - `workspace_management` 提供的信任读写在这里生效：显式 `trust=false` 且未受信任时返回
//!   `NotTrusted`，`trust=true` 登记信任并把响应里的 `trusted` 置真；
//! - 缺少依赖时插件不激活。

#[path = "../support/session_meta_cwd.rs"]
mod doubles;

use super::support::http::{FakeHttpPlugin, RecordedRoutes};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::codeagent::event_envelope::unpack;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_cwd::SessionMetaCwdPlugin;
use codeagent_plugin_storage::{StorageConfig, StoragePlugin};
use codeagent_plugin_workspace_management::{WorkspaceConfig, WorkspacePlugin, WorkspaceService};
use context_management_contracts::EventEnvelope;
use context_management_contracts::session::service::SessionMetaCwdService;
use context_management_contracts::session::service::session_meta::SessionMetaCreateEvent;
use context_management_contracts::session::service::session_meta_cwd::events::{
    SessionCwdChangeEvent, SessionCwdChangeSyncEvent,
};
use context_management_contracts::session::session_meta::MetaCreatePayload;
use context_management_contracts::session::session_meta::MetaValue;
use context_management_contracts::session::session_meta_cwd::{CwdError, SessionCwdChangePayload};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
    sdk::FunctionPlugin,
};
use core_contracts::SessionId;
use core_runtime_services::event_scopes::{
    EventScopeBinding, EventScopesService, SessionVisibility, normalize_workspace,
};
use tokio::runtime::Handle;
use tokio::time::timeout;

use doubles::{
    CwdFakeMeta, CwdFakeSession, CwdFakeTranscript, FakeMetaServicePlugin, FakePendingInitsPlugin,
    FakeSessionServicePlugin, FakeTranscriptServicePlugin,
};

/// 一个测试用真实目录。
fn directory(root: &std::path::Path, name: &str) -> std::path::PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// 订阅到的目录变更：外层会话标识在前，业务属性在后。
type RecordedChanges = Arc<Mutex<Vec<(SessionId, SessionCwdChangePayload)>>>;
/// 同步刷新订阅者共享的完成标记与记录列表。
type SyncState = (Arc<AtomicBool>, RecordedChanges);

/// 挂一个订阅 `session-management/session/cwd_change` 的插件，把载荷收进共享列表。
async fn record_changes(
    runtime: &Runtime,
    payloads: Arc<RecordedChanges>,
) -> cordis_plugin_sdk::FiberHandle {
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.session-cwd-changes",
                |ctx: PluginRunContext, payloads: Arc<RecordedChanges>| async move {
                    ctx.on(Listener::<SessionCwdChangeEvent>::observer(
                        move |_ctx, envelope: EventEnvelope<SessionCwdChangePayload>| {
                            let (session_id, payload) = unpack(envelope);
                            let payloads = Arc::clone(&payloads);
                            async move {
                                payloads.lock().unwrap().push((session_id, payload));
                                Ok(())
                            }
                        },
                    )
                    .options(ListenerOptions::global()))
                        .map_err(std::io::Error::other)?;
                    Ok::<_, std::io::Error>(())
                },
            )
            .inject(InjectSpec::none()),
            Arc::clone(&payloads),
        )
        .await
        .unwrap()
}

/// 挂一个同步刷新订阅者：等待片刻写入记录并置位完成标记；另挂一个返回失败的订阅者确认失败
/// 只被发布方记日志、不影响 `cd`。
async fn record_sync_changes(
    runtime: &Runtime,
    done: Arc<AtomicBool>,
    payloads: RecordedChanges,
) -> cordis_plugin_sdk::FiberHandle {
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.session-cwd-sync-changes",
                |ctx: PluginRunContext, args: Arc<SyncState>| async move {
                    let (done, payloads) = (*args).clone();
                    ctx.on(Listener::<SessionCwdChangeSyncEvent>::observer(
                        move |_ctx, envelope| {
                            let done = Arc::clone(&done);
                            let payloads = Arc::clone(&payloads);
                            async move {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                                let (session_id, payload) = unpack(envelope);
                                payloads.lock().unwrap().push((session_id, payload));
                                done.store(true, Ordering::SeqCst);
                                Ok(())
                            }
                        },
                    )
                    .options(ListenerOptions::global()))
                        .map_err(std::io::Error::other)?;
                    ctx.on(Listener::<SessionCwdChangeSyncEvent>::observer(
                        |_ctx, _envelope: EventEnvelope<SessionCwdChangePayload>| async move {
                            Err(cordis_plugin_sdk::CallbackError::new(
                                "sync subscriber failed",
                            ))
                        },
                    )
                    .options(ListenerOptions::global()))
                        .map_err(std::io::Error::other)?;
                    Ok::<_, std::io::Error>(())
                },
            )
            .inject(InjectSpec::none()),
            (done, payloads),
        )
        .await
        .unwrap()
}

/// 等到收到至少一条目录变更事件；超时返回已收到的内容。
async fn changes_within(
    payloads: &Arc<RecordedChanges>,
    expected: usize,
) -> Vec<(SessionId, SessionCwdChangePayload)> {
    let _ = timeout(Duration::from_secs(5), async {
        while payloads.lock().unwrap().len() < expected {
            tokio::task::yield_now().await;
        }
    })
    .await;
    payloads.lock().unwrap().clone()
}

/// 等到会话元数据替身记录到至少 `expected` 条写入；超时返回已记录的内容。
async fn meta_writes_within(meta: &CwdFakeMeta, expected: usize) -> Vec<doubles::CwdMetaWrite> {
    let _ = timeout(Duration::from_secs(5), async {
        while meta.writes().len() < expected {
            tokio::task::yield_now().await;
        }
    })
    .await;
    meta.writes()
}

#[tokio::test]
async fn cd_through_the_published_service_emits_a_directory_change_event() {
    let root = tempfile::tempdir().unwrap();
    let from = directory(root.path(), "from");
    let to = directory(root.path(), "to");
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let session = Arc::new(CwdFakeSession::new());
    let session_id = SessionId::from("session-cwd-plugin");
    session.register(&session_id, from.clone());
    let transcript = Arc::new(CwdFakeTranscript::new());
    let meta = Arc::new(CwdFakeMeta::new());
    let payloads: Arc<RecordedChanges> = Default::default();
    let mut fibers = Vec::new();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeSessionServicePlugin, Arc::clone(&session)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(FakeTranscriptServicePlugin, Arc::clone(&transcript)).unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakePendingInitsPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeMetaServicePlugin, Arc::clone(&meta)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(record_changes(&runtime, Arc::clone(&payloads)).await);
    // 真实的 workspace_management 提供信任判定：它依赖基础存储与 HTTP 服务。
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(
                FakeHttpPlugin {
                    routes: RecordedRoutes::default(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(StoragePlugin, StorageConfig::default()).unwrap())
            .await
            .unwrap(),
    );
    // 信任状态经配置模块读写；主目录指向本用例的临时目录。
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(
                codeagent_plugin_configuration_and_feature_flags::SettingsPlugin,
                Some(
                    codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths {
                        home_dir: root.path().to_owned(),
                        user_dir: root.path().join("user"),
                        additional_dir: None,
                    },
                ),
            )
            .unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(
                WorkspacePlugin,
                WorkspaceConfig {
                    database_path: root.path().join("workspace_management.db"),
                    session_directory_source: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap(),
    );
    // 真实的事件作用域注册表：会话先绑在旧目录上，`cd` 成功后应改绑到新目录。
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(EventScopesPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    // 会话在会话插件登记时绑定的作用域：代次与替身句柄一致（1），目录是切换前的目录。
    let scopes = ctx.service_snapshot::<EventScopesService>().unwrap();
    let from_key = normalize_workspace(&from.to_string_lossy()).unwrap();
    scopes
        .0
        .bind_session(session_id.as_str(), &from_key, 1, SessionVisibility::Public)
        .unwrap();

    let service = ctx.service_snapshot::<SessionMetaCwdService>().unwrap();
    let change = service
        .api
        .set_cwd(&session_id, to.clone(), Some(true))
        .await
        .unwrap();

    assert_eq!(change.previous_directory, from);
    assert_eq!(change.directory, to);
    assert!(change.trusted, "trust=true 登记信任后响应 trusted 为真");
    assert!(
        ctx.service_snapshot::<WorkspaceService>()
            .unwrap()
            .is_trusted(&to)
            .await
            .unwrap(),
        "trust=true 应把目标目录写入全局信任状态"
    );
    assert_eq!(session.cwd_of(&session_id), Some(to.clone()));
    assert_eq!(
        transcript.relocations(),
        vec![(session_id.clone(), to.clone())]
    );
    let writes = meta_writes_within(&meta, 1).await;
    assert_eq!(writes.len(), 1, "cd 成功后应写入一条工作目录记录");
    assert_eq!(writes[0].0, "session-meta-cwd");
    assert_eq!(writes[0].1, "cwd");
    assert_eq!(
        writes[0].2,
        MetaValue::String(to.to_string_lossy().into_owned())
    );
    let changes = changes_within(&payloads, 1).await;
    assert_eq!(changes.len(), 1, "cd 完成后应发布一次 session/cwd_change");
    assert_eq!(changes[0].0, session_id);
    assert_eq!(changes[0].1.directory, to);
    assert_eq!(
        changes[0].1.previous_directory, change.previous_directory,
        "事件应带上变更前的工作目录"
    );
    assert!(changes[0].1.trusted);
    let to_key = normalize_workspace(&to.to_string_lossy()).unwrap();
    let bound = scopes
        .0
        .session(session_id.as_str())
        .and_then(|binding| binding.origin().workspace.clone());
    assert_eq!(bound, Some(to_key), "cd 成功后会话作用域改绑到新目录");

    for fiber in fibers {
        let _ = fiber.dispose().await;
    }
}

#[tokio::test]
async fn cd_awaits_sync_change_subscribers_and_ignores_their_failures() {
    let root = tempfile::tempdir().unwrap();
    let from = directory(root.path(), "from");
    let to = directory(root.path(), "to");
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let session = Arc::new(CwdFakeSession::new());
    let session_id = SessionId::from("session-cwd-sync");
    session.register(&session_id, from.clone());
    let transcript = Arc::new(CwdFakeTranscript::new());
    let meta = Arc::new(CwdFakeMeta::new());
    let done = Arc::new(AtomicBool::new(false));
    let sync_payloads = Arc::new(Mutex::new(Vec::new()));
    let mut fibers = Vec::new();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeSessionServicePlugin, Arc::clone(&session)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(FakeTranscriptServicePlugin, Arc::clone(&transcript)).unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakePendingInitsPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeMetaServicePlugin, Arc::clone(&meta)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(record_sync_changes(&runtime, Arc::clone(&done), Arc::clone(&sync_payloads)).await);
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );

    let service = ctx.service_snapshot::<SessionMetaCwdService>().unwrap();
    let change = service
        .api
        .set_cwd(&session_id, to.clone(), Some(true))
        .await
        .unwrap();
    assert!(done.load(Ordering::SeqCst), "cd 必须等到同步刷新订阅者完成");
    {
        let recorded = sync_payloads.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, session_id);
        assert_eq!(recorded[0].1.directory, to);
        assert_eq!(recorded[0].1.previous_directory, change.previous_directory);
    }

    for fiber in fibers {
        let _ = fiber.dispose().await;
    }
}

/// 目标工作区观察者拒绝绑定时 cd 报错并回滚；撤掉拒绝后重试成功并改绑到新工作区。
#[tokio::test]
async fn a_rejected_scope_rebind_fails_cd_and_allows_retry() {
    let root = tempfile::tempdir().unwrap();
    let from = directory(root.path(), "from");
    let to = directory(root.path(), "to");
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let session = Arc::new(CwdFakeSession::new());
    let session_id = SessionId::from("session-cwd-scope-reject");
    session.register(&session_id, from.clone());
    let transcript = Arc::new(CwdFakeTranscript::new());
    let meta = Arc::new(CwdFakeMeta::new());
    let payloads: Arc<RecordedChanges> = Default::default();
    let mut fibers = Vec::new();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeSessionServicePlugin, Arc::clone(&session)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(FakeTranscriptServicePlugin, Arc::clone(&transcript)).unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakePendingInitsPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeMetaServicePlugin, Arc::clone(&meta)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(record_changes(&runtime, Arc::clone(&payloads)).await);
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(EventScopesPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );

    let scopes = ctx.service_snapshot::<EventScopesService>().unwrap();
    let from_key = normalize_workspace(&from.to_string_lossy()).unwrap();
    let to_key = normalize_workspace(&to.to_string_lossy()).unwrap();
    scopes
        .0
        .bind_session(session_id.as_str(), &from_key, 1, SessionVisibility::Public)
        .unwrap();
    let reject_key = to_key.clone();
    let reject = scopes
        .0
        .observe(Arc::new(move |binding: EventScopeBinding| {
            if binding.origin().workspace.as_deref() == Some(reject_key.as_str()) {
                Err("workspace observer rejected".into())
            } else {
                Ok(())
            }
        }))
        .unwrap();

    let service = ctx.service_snapshot::<SessionMetaCwdService>().unwrap();
    let error = service
        .api
        .set_cwd(&session_id, to.clone(), Some(true))
        .await
        .unwrap_err();
    assert!(matches!(error, CwdError::Migration(_)), "实得 {error:?}");
    assert_eq!(session.cwd_of(&session_id), Some(from.clone()));
    assert_eq!(
        meta.value("session-meta-cwd", "cwd"),
        Some(MetaValue::String(from.to_string_lossy().into_owned())),
        "改绑失败后 cwd 元数据应回到原目录"
    );
    assert!(
        payloads.lock().unwrap().is_empty(),
        "改绑失败不得发布 cwd_change 事件"
    );
    let bound = scopes
        .0
        .session(session_id.as_str())
        .and_then(|binding| binding.origin().workspace.clone());
    assert_eq!(bound, Some(from_key), "改绑失败后作用域保持原绑定");

    drop(reject);
    let change = service
        .api
        .set_cwd(&session_id, to.clone(), Some(true))
        .await
        .unwrap();
    assert_eq!(change.directory, to);
    let bound = scopes
        .0
        .session(session_id.as_str())
        .and_then(|binding| binding.origin().workspace.clone());
    assert_eq!(bound, Some(to_key), "重试成功应改绑到新工作区");
    let changes = changes_within(&payloads, 1).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].1.directory, to);

    for fiber in fibers {
        let _ = fiber.dispose().await;
    }
}

/// `inject` 声明的是必选依赖：依赖缺席时插件挂着不激活，依赖稍后出现才发布服务。
#[tokio::test]
async fn the_plugin_waits_for_the_required_services() {
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let pending = ctx
        .spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
        .await
        .unwrap();

    assert!(
        ctx.service_snapshot::<SessionMetaCwdService>().is_err(),
        "依赖缺席时不应发布工作区服务"
    );

    let session = Arc::new(CwdFakeSession::new());
    let transcript = Arc::new(CwdFakeTranscript::new());
    let meta = Arc::new(CwdFakeMeta::new());
    let mut fibers = vec![pending];
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeSessionServicePlugin, Arc::clone(&session)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(FakeTranscriptServicePlugin, Arc::clone(&transcript)).unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakePendingInitsPlugin, ()).unwrap())
            .await
            .unwrap(),
    );

    assert!(
        ctx.service_snapshot::<SessionMetaCwdService>().is_err(),
        "会话元数据服务缺席时插件仍不激活"
    );

    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeMetaServicePlugin, Arc::clone(&meta)).unwrap())
            .await
            .unwrap(),
    );

    assert!(
        ctx.service_snapshot::<SessionMetaCwdService>().is_ok(),
        "依赖就位后应发布工作区服务"
    );

    for fiber in fibers {
        let _ = fiber.dispose().await;
    }
}

/// 插件订阅 `session-management/session-meta/create`：收到创建钩子后把会话当前的工作目录写入 session-meta。
#[tokio::test]
async fn session_meta_create_records_the_current_directory() {
    let root = tempfile::tempdir().unwrap();
    let created = directory(root.path(), "created");
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let session = Arc::new(CwdFakeSession::new());
    let session_id = SessionId::from("session-cwd-create");
    session.register(&session_id, created.clone());
    let transcript = Arc::new(CwdFakeTranscript::new());
    let meta = Arc::new(CwdFakeMeta::new());
    let mut fibers = Vec::new();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeSessionServicePlugin, Arc::clone(&session)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(FakeTranscriptServicePlugin, Arc::clone(&transcript)).unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakePendingInitsPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeMetaServicePlugin, Arc::clone(&meta)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );

    ctx.emit::<SessionMetaCreateEvent>(envelope_for::<SessionMetaCreateEvent, _>(
        &session_id.clone(),
        MetaCreatePayload {
            params: Default::default(),
        },
    ))
    .unwrap();
    let writes = meta_writes_within(&meta, 1).await;

    assert_eq!(writes.len(), 1, "创建钩子应写入一条工作目录记录");
    assert_eq!(writes[0].0, "session-meta-cwd");
    assert_eq!(writes[0].1, "cwd");
    assert_eq!(
        writes[0].2,
        MetaValue::String(created.to_string_lossy().into_owned()),
        "写入的是会话当前的工作目录"
    );

    for fiber in fibers {
        let _ = fiber.dispose().await;
    }
}

/// 装配层把 `workspace_management` 的信任判定带进业务实现：信任来源缺席时显式拒绝未受信任
/// 目录、未声明信任时放行但 `trusted` 为假。
#[tokio::test]
async fn an_untrusted_directory_is_rejected_through_the_published_service() {
    let root = tempfile::tempdir().unwrap();
    let from = directory(root.path(), "from");
    let to = directory(root.path(), "to");
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let session = Arc::new(CwdFakeSession::new());
    let session_id = SessionId::from("session-cwd-untrusted");
    session.register(&session_id, from.clone());
    let transcript = Arc::new(CwdFakeTranscript::new());
    let meta = Arc::new(CwdFakeMeta::new());
    let mut fibers = Vec::new();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeSessionServicePlugin, Arc::clone(&session)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(FakeTranscriptServicePlugin, Arc::clone(&transcript)).unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakePendingInitsPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeMetaServicePlugin, Arc::clone(&meta)).unwrap())
            .await
            .unwrap(),
    );
    // 不挂 workspace_management：信任来源缺席，两个子目录都按未受信任处理。
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );

    let service = ctx.service_snapshot::<SessionMetaCwdService>().unwrap();
    let error = service
        .api
        .set_cwd(&session_id, to.clone(), Some(false))
        .await
        .unwrap_err();

    assert_eq!(error, CwdError::NotTrusted(to.clone()));
    assert_eq!(session.cwd_of(&session_id), Some(from), "被拦下时目录不变");
    assert!(transcript.flush_calls().is_empty(), "被拦下时不得 flush");

    let change = service
        .api
        .set_cwd(&session_id, to.clone(), None)
        .await
        .unwrap();
    assert_eq!(change.directory, to);
    assert!(!change.trusted, "缺少信任来源时 trusted 为 false");

    for fiber in fibers {
        let _ = fiber.dispose().await;
    }
}
