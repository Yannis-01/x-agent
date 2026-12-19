//! `session-archive` 的业务与装配测试：在真实栈（transcript + 内存后端 + session-meta + session +
//! session-meta-tag + session-archive）上验证归档即写入 `archived` 标签、列表默认过滤归档会话、
//! 会话响应带归档时间、删除编排与删除报告、过期清理、定期清理的配置开关，以及删除前等待
//! 在途的标题生成。
//!
//! `DELETE` 端点归 `session` 插件，它的 HTTP 行为在 `http` 模块里验证；这里只验证归档插件
//! 不注册端点，以及归档时间的线上形状。

use super::support;
use super::support::http::call;
use agent_plugin_http::Method;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_archive::cleanup::CLEANUP_PERIOD_KEY;
use codeagent_plugin_session_management::codeagent::session_archive::cleanup::SETTINGS_OWNER;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::session_meta_title::SessionMetaTitle;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_archive::SessionArchiveConfig;
use codeagent_plugin_session_management::plugin::codeagent::session_archive::SessionArchivePlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_tag::SessionMetaTagPlugin;
use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, Document, EffectiveHash, FieldType, Registration, SettingsError,
    SettingsValue, WorkspaceBinding, WorkspaceConfigView, WorkspaceHandle, WriteFields,
    WriteResult,
};
use context_management_contracts::session::service::{
    SessionArchiveService, SessionMetaService, SessionMetaTagService, SessionMetaTitleService,
    SessionService,
};
use context_management_contracts::session::session::{
    CreateSessionParams, ListSessionsParams, SessionError, SessionResponse,
};
use context_management_contracts::session::session_archive::ArchiveError;
use context_management_contracts::session::session_meta::MetaError;
use context_management_contracts::session::session_meta_title::{SessionMetaTitleApi, TitleSource};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{
    Context, FiberHandle, FiberState, InjectSpec, Plugin, PluginRunContext, Runtime,
    sdk::FunctionPlugin,
};
use core_contracts::SessionId;
use futures_util::future::BoxFuture;
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 归档会话的修改时间（epoch 毫秒）：归档时间取它，期望值才能写成字面量。
const UPDATED_AT_MS: u64 = 1_700_000_000_000_u64;

const DELETE_V1: (Method, &str) = (Method::DELETE, "/api/v1/session/{session_id}");
const DELETE_V2: (Method, &str) = (Method::DELETE, "/api/v2/session/{session_id}");
const GET_V2: (Method, &str) = (Method::GET, "/api/v2/session/{session_id}");

/// 标题服务替身的配置：记录收到的等待调用，并按 `delay` 停顿。
struct FakeTitleConfig {
    waits: Arc<Mutex<Vec<(String, Duration, bool)>>>,
    delay: Duration,
}

/// 定时触发测试使用的清理周期：足够短，一个测试里能等过多个周期。
const TICK: Duration = Duration::from_millis(20_u64);

/// 内存配置假件：`cleanupPeriodDays` 可以在测试中改写，并记录字段声明。
#[derive(Clone, Default)]
struct FakeSettings {
    period_days: Arc<Mutex<Option<i64>>>,
    registrations: Arc<Mutex<Vec<Registration>>>,
}

impl FakeSettings {
    fn with_period(days: Option<i64>) -> Arc<Self> {
        let settings = Arc::new(Self::default());
        settings.set_period(days);
        settings
    }

    fn set_period(&self, days: Option<i64>) {
        *self.period_days.lock().unwrap() = days;
    }

    /// 收到的字段声明：`(拥有者, 字段名, 类型)`。
    fn declared(&self) -> Vec<(String, String, FieldType)> {
        self.registrations
            .lock()
            .unwrap()
            .iter()
            .flat_map(|registration| {
                registration
                    .fields
                    .iter()
                    .map(move |field| (registration.owner.clone(), field.path.clone(), field.kind))
            })
            .collect()
    }
}

impl SettingsBackend for FakeSettings {
    fn register_fields(&self, registration: Registration) -> Result<(), SettingsError> {
        self.registrations.lock().unwrap().push(registration);
        Ok(())
    }

    fn bind_workspace(&self, _binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        Box::pin(async {
            Ok(BoundWorkspace::new(
                WorkspaceHandle::new("session-archive-test"),
                |_| {},
            ))
        })
    }

    fn read_config<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _source: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        let days = *self.period_days.lock().unwrap();
        let value = days
            .map(|days| serde_json::from_value::<SettingsValue>(serde_json::json!(days)).unwrap());
        Box::pin(async move {
            let mut effective = Document::new();
            if let Some(value) = value {
                effective.insert(CLEANUP_PERIOD_KEY.to_owned(), value);
            }
            Ok(ConfigRead::Workspace(WorkspaceConfigView {
                effective,
                effective_hash: EffectiveHash::from_bytes([0_u8; 32_usize]),
                layers: Vec::new(),
                diagnostics: Vec::new(),
            }))
        })
    }

    fn write_fields<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("装配测试只读配置".to_owned())) })
    }

    fn write_fields_as<'a>(
        &'a self,
        _owner: &'a str,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("装配测试只读配置".to_owned())) })
    }
}

/// 装配选项。
#[derive(Default)]
struct Options {
    recovery: Option<
        Arc<agent_runtime_contracts::services::execution_and_scheduling::AgentRecoveryService>,
    >,
    /// `Some` 时不挂真实的标题插件，改由替身发布标题服务。
    titles: Option<FakeTitleConfig>,
    /// 为真时不挂载归档插件。
    without_archive: bool,
    /// 为真时不挂 HTTP 服务。
    without_http: bool,
    /// `Some` 时发布假配置服务，归档插件经它读取清理配置。
    settings: Option<Arc<FakeSettings>>,
    /// 归档插件的清理周期；为零时插件使用生产值（一天）。
    cleanup_interval: Duration,
}

/// 装配好的真实栈，以及记录路由的假 HTTP 服务。
struct Mounted {
    session_plugin: SessionPlugin,
    // 运行时随装配结果一起存活到测试结束。
    _runtime: Runtime,
    root: Context,
    backend: support::InMemoryBackend,
    routes: support::http::RecordedRoutes,
    fibers: Vec<FiberHandle>,
}

impl Mounted {
    async fn start(dir: &Path) -> Self {
        Self::start_with(dir, Options::default()).await
    }

    /// 按 [`Options`] 装配。
    async fn start_with(dir: &Path, options: Options) -> Self {
        let (runtime, root) = support::runtime();
        let routes = support::http::RecordedRoutes::default();
        let backend = support::InMemoryBackend::new();
        let mut fibers = Vec::new();
        if !options.without_http {
            fibers.push(
                root.plugin(
                    support::http::FakeHttpPlugin {
                        routes: routes.clone(),
                    },
                    (),
                )
                .await
                .unwrap(),
            );
        }
        if let Some(recovery) = options.recovery {
            use agent_runtime_contracts::services::execution_and_scheduling::AgentRecoveryService;
            fibers.push(
                root.plugin(
                    FunctionPlugin::new(
                        "test.archive-recovery",
                        |ctx: PluginRunContext, input: Arc<Arc<AgentRecoveryService>>| async move {
                            ctx.provide(input.as_ref().clone()).unwrap();
                            Ok::<_, Infallible>(())
                        },
                    )
                    .inject(InjectSpec::none()),
                    recovery,
                )
                .await
                .unwrap(),
            );
        }
        if let Some(settings) = &options.settings {
            for (name, publish) in [("test.settings", false), ("test.settings-registry", true)] {
                fibers.push(
                    root.plugin(
                        FunctionPlugin::new(
                            name,
                            |ctx: PluginRunContext, input: Arc<(Arc<FakeSettings>, bool)>| {
                                async move {
                                    let (settings, registry) = (*input).clone();
                                    let backend = settings as Arc<dyn SettingsBackend>;
                                    if registry {
                                        ctx.provide(Arc::new(ConfigSchemaRegistry::new(backend)))
                                            .unwrap();
                                    } else {
                                        ctx.provide(Arc::new(SettingsProvider::new(backend)))
                                            .unwrap();
                                    }
                                    Ok::<_, Infallible>(())
                                }
                            },
                        )
                        .inject(InjectSpec::none()),
                        (Arc::clone(settings), publish),
                    )
                    .await
                    .unwrap(),
                );
            }
        }
        fibers.push(root.plugin(Transcript::new(), ()).await.unwrap());
        root.service_snapshot::<TranscriptService>()
            .unwrap()
            .api
            .register_store(Box::new(backend.clone()))
            .unwrap();
        fibers.push(
            root.plugin(
                SessionMetaPlugin,
                SessionMetaConfig {
                    db_path: Some(dir.join("session_meta.db")),
                    ..Default::default()
                },
            )
            .await
            .unwrap(),
        );
        let session_plugin = SessionPlugin::default();
        fibers.push(
            root.plugin(session_plugin.clone(), support::test_config(dir))
                .await
                .unwrap(),
        );
        fibers.push(root.plugin(SessionMetaTagPlugin, ()).await.unwrap());
        if let Some(config) = options.titles {
            fibers.push(root.plugin(FakeTitlePlugin { config }, ()).await.unwrap());
        }
        if !options.without_archive {
            fibers.push(
                root.plugin(
                    SessionArchivePlugin(session_plugin.clone()),
                    SessionArchiveConfig {
                        cleanup_interval: options.cleanup_interval,
                    },
                )
                .await
                .unwrap(),
            );
            assert_eq!(
                fibers.last().unwrap().ready().await.unwrap().state,
                FiberState::Active
            );
        }
        Self {
            session_plugin,
            _runtime: runtime,
            root,
            backend,
            routes,
            fibers,
        }
    }

    fn archive(&self) -> Arc<SessionArchiveService> {
        self.root
            .service_snapshot::<SessionArchiveService>()
            .unwrap()
    }

    /// 归档插件的运行句柄：装配时它是最后挂载的插件。
    fn archive_fiber(&self) -> FiberHandle {
        self.fibers.last().unwrap().clone()
    }

    /// 等过若干个清理周期。
    async fn wait_ticks(&self, ticks: u32) {
        tokio::time::sleep(TICK.saturating_mul(ticks)).await;
    }
}

/// 直接用会话服务建一个会话。
async fn create(root: &Context) -> SessionId {
    root.service_snapshot::<SessionService>()
        .unwrap()
        .api
        .create_session(CreateSessionParams::default())
        .await
        .unwrap()
        .context
        .session_id
}

async fn close(root: &Context, id: &SessionId) {
    root.service_snapshot::<SessionService>()
        .unwrap()
        .api
        .close_session(id, None)
        .await
        .unwrap();
}

/// 建一个**有内容**的会话：没有消息的会话不落盘、也不进列表（见延迟落盘），
/// 归档与清理用例需要的是一个真实存在的会话。
async fn create_with_message(root: &Context) -> SessionId {
    let id = create(root).await;
    root.service_snapshot::<SessionService>()
        .unwrap()
        .api
        .append_message(&id, support::user_message("msg-1", "hello"), None)
        .await
        .unwrap();
    id
}

async fn get(root: &Context, id: &SessionId) -> Result<SessionResponse, SessionError> {
    root.service_snapshot::<SessionService>()
        .unwrap()
        .api
        .get_session(id)
        .await
}

/// 会话列表里全部会话的 ID；`include_archived` 原样透传。
async fn list_ids(root: &Context, include_archived: Option<bool>) -> Vec<String> {
    root.service_snapshot::<SessionService>()
        .unwrap()
        .api
        .list_sessions(list_params(include_archived))
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.info.id.to_string())
        .collect()
}

fn list_params(include_archived: Option<bool>) -> ListSessionsParams {
    ListSessionsParams {
        directory: None,
        workspace_id: None,
        scope: None,
        path: None,
        roots: None,
        start: None,
        end: None,
        search: None,
        limit: None,
        offset: None,
        include_worktrees: None,
        exclude_current_session: None,
        exclude_team: None,
        include_archived,
        with_sub_session: None,
    }
}

#[tokio::test]
async fn archiving_hides_the_session_by_default_and_stamps_the_archive_time() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let id = create_with_message(&mounted.root).await;
    mounted.backend.touch(&id, UPDATED_AT_MS);
    let archive = mounted.archive();

    archive.api.archive_session(&id, true).await.unwrap();

    assert!(
        list_ids(&mounted.root, None).await.is_empty(),
        "默认列表不含归档会话"
    );
    assert_eq!(
        list_ids(&mounted.root, Some(true)).await,
        [id.to_string()],
        "include_archived 时归档会话可见"
    );
    let session = get(&mounted.root, &id).await.unwrap();
    assert_eq!(session.tag.as_deref(), Some("archived"));
    assert_eq!(
        session.info.time.archived.as_deref(),
        Some("1700000000000"),
        "归档时间是转录的修改时间"
    );
    let (_, body) = call(
        &mounted.routes,
        GET_V2,
        &format!("/api/v2/session/{id}"),
        None,
    )
    .await;
    assert_eq!(body["tag"], "archived", "{body}");
    assert_eq!(
        body["time"]["archived"].as_f64(),
        Some(1_700_000_000_000_f64)
    );
    assert_eq!(
        body["time"]["updated"].as_f64(),
        Some(1_700_000_000_000_f64)
    );

    archive.api.archive_session(&id, false).await.unwrap();

    let session = get(&mounted.root, &id).await.unwrap();
    assert_eq!(session.info.time.archived, None, "取消归档后不再带归档时间");
    assert_eq!(list_ids(&mounted.root, None).await, [id.to_string()]);
    let (_, body) = call(
        &mounted.routes,
        GET_V2,
        &format!("/api/v2/session/{id}"),
        None,
    )
    .await;
    assert!(
        body["time"].get("archived").is_none(),
        "未归档的会话不输出 time.archived: {body}"
    );
}

#[tokio::test]
async fn archive_rejects_malformed_and_unknown_session_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let archive = mounted.archive();

    let malformed = SessionId::from("not-a-session-id");
    assert!(matches!(
        archive.api.archive_session(&malformed, true).await,
        Err(ArchiveError::InvalidSessionId)
    ));
    assert!(matches!(
        archive
            .api
            .delete_session(&malformed, Duration::from_secs(5_u64))
            .await,
        Err(ArchiveError::InvalidSessionId)
    ));

    let missing = SessionId::from("00000000-0000-4000-8000-000000000000");
    assert!(matches!(
        archive.api.archive_session(&missing, true).await,
        Err(ArchiveError::NotFound)
    ));
    assert!(matches!(
        archive
            .api
            .delete_session(&missing, Duration::from_secs(5_u64))
            .await,
        Err(ArchiveError::NotFound)
    ));
}

/// 归档不要求会话在本进程打开：已关闭的会话（转录保留）照常可以归档、改标签与取消归档。
#[tokio::test]
async fn a_closed_session_can_still_be_tagged_archived_and_unarchived() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let id = create_with_message(&mounted.root).await;
    // 关闭后离开内存，转录与元数据保留：此后它在本进程没有活跃登记。
    mounted
        .root
        .service_snapshot::<SessionService>()
        .unwrap()
        .api
        .close_session(&id, None)
        .await
        .unwrap();

    mounted
        .root
        .service_snapshot::<SessionMetaTagService>()
        .unwrap()
        .api
        .set_tag(&id, Some("feat"))
        .await
        .unwrap();
    assert_eq!(
        get(&mounted.root, &id).await.unwrap().tag.as_deref(),
        Some("feat")
    );

    mounted
        .archive()
        .api
        .archive_session(&id, true)
        .await
        .unwrap();
    assert!(
        list_ids(&mounted.root, None).await.is_empty(),
        "已关闭的会话归档后同样从默认列表隐藏"
    );
    assert_eq!(list_ids(&mounted.root, Some(true)).await, [id.to_string()]);
    assert_eq!(
        get(&mounted.root, &id).await.unwrap().tag.as_deref(),
        Some("archived")
    );

    mounted
        .archive()
        .api
        .archive_session(&id, false)
        .await
        .unwrap();
    assert_eq!(list_ids(&mounted.root, None).await, [id.to_string()]);
}

#[tokio::test]
async fn deleting_a_session_reports_the_removed_transcript_and_a_repeat_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let id = create_with_message(&mounted.root).await;
    let archive = mounted.archive();

    let report = archive
        .api
        .delete_session(&id, Duration::from_secs(5_u64))
        .await
        .unwrap();

    assert_eq!(report.session_id, id);
    assert!(report.transcript_removed, "删除后转录已不存在");
    assert_eq!(report.generation, 0_u64);
    assert!(report.unfinished_resources.is_empty());
    assert!(matches!(
        get(&mounted.root, &id).await,
        Err(SessionError::NotFound)
    ));
    assert!(matches!(
        archive
            .api
            .delete_session(&id, Duration::from_secs(5_u64))
            .await,
        Err(ArchiveError::NotFound)
    ));
}

#[tokio::test]
async fn cleanup_removes_only_sessions_updated_before_the_cutoff() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let older = create_with_message(&mounted.root).await;
    let newer = create_with_message(&mounted.root).await;
    close(&mounted.root, &older).await;
    close(&mounted.root, &newer).await;
    mounted.backend.touch(&older, 1_000_u64);
    mounted.backend.touch(&newer, 2_000_u64);
    let sessions = mounted.root.service_snapshot::<SessionService>().unwrap();

    // 截止时刻落在两个会话的修改时间之间：保留时长 = 当前时刻 - 1500 ms。
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let result = mounted
        .archive()
        .api
        .cleanup_expired_sessions(Duration::from_millis(now_ms - 1_500_u64))
        .await;

    assert_eq!((result.messages, result.errors), (1_u32, 0_u32));
    assert!(matches!(
        sessions.api.get_session(&older).await,
        Err(SessionError::NotFound)
    ));
    assert!(sessions.api.get_session(&newer).await.is_ok());

    // 按保留时长清理：保留 0 秒即删除修改时间早于当前时刻的全部会话。
    let result = mounted
        .archive()
        .api
        .cleanup_expired_sessions(Duration::ZERO)
        .await;
    assert_eq!((result.messages, result.errors), (1_u32, 0_u32));
    assert!(matches!(
        sessions.api.get_session(&newer).await,
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn waiting_for_title_generation_follows_the_generation_of_that_session() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let titles = SessionMetaTitle::new(
        mounted
            .root
            .service_snapshot::<SessionMetaService>()
            .unwrap(),
    );
    let id = SessionId::from("waiting");

    // 没有在途生成：立即返回。
    let started = Instant::now();
    titles
        .wait_pending_title(&id, Duration::from_secs(5_u64))
        .await;
    assert!(started.elapsed() < Duration::from_millis(200_u64));

    // 在途生成在 100 ms 后结束：等待随之结束，而不是等到时限。
    let guard = titles.try_begin_generation(&id).unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100_u64)).await;
        drop(guard);
    });
    let started = Instant::now();
    titles
        .wait_pending_title(&id, Duration::from_secs(5_u64))
        .await;
    assert!(started.elapsed() >= Duration::from_millis(80_u64));
    assert!(started.elapsed() < Duration::from_secs(2_u64));

    // 只等本会话：别的会话在生成时立即返回。
    let _other = titles
        .try_begin_generation(&SessionId::from("other"))
        .unwrap();
    let started = Instant::now();
    titles
        .wait_pending_title(&id, Duration::from_secs(5_u64))
        .await;
    assert!(started.elapsed() < Duration::from_millis(200_u64));

    // 生成一直不结束：到时限返回。
    let _held = titles.try_begin_generation(&id).unwrap();
    let started = Instant::now();
    titles
        .wait_pending_title(&id, Duration::from_millis(50_u64))
        .await;
    assert!(started.elapsed() >= Duration::from_millis(40_u64));
    assert!(started.elapsed() < Duration::from_millis(500_u64));
}

#[tokio::test]
async fn deletion_waits_for_title_generation_before_deleting() {
    let dir = tempfile::tempdir().unwrap();
    let waits: Arc<Mutex<Vec<(String, Duration, bool)>>> = Arc::default();
    let mounted = Mounted::start_with(
        dir.path(),
        Options {
            titles: Some(FakeTitleConfig {
                waits: Arc::clone(&waits),
                delay: Duration::from_millis(100_u64),
            }),
            ..Default::default()
        },
    )
    .await;
    let id = create_with_message(&mounted.root).await;

    let started = Instant::now();
    let report = mounted
        .archive()
        .api
        .delete_session(&id, Duration::from_secs(30_u64))
        .await
        .unwrap();

    assert!(
        started.elapsed() >= Duration::from_millis(80_u64),
        "删除必须等标题生成的等待结束"
    );
    assert_eq!(
        waits.lock().unwrap().as_slice(),
        [(id.to_string(), Duration::from_secs(5_u64), true,)],
        "等待上限是 5 s，且等待开始时会话仍然存在"
    );
    assert!(report.transcript_removed);
}

#[tokio::test]
async fn the_delete_endpoint_belongs_to_the_session_plugin() {
    for with_archive in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mounted = Mounted::start_with(
            dir.path(),
            Options {
                without_archive: !with_archive,
                ..Default::default()
            },
        )
        .await;
        assert!(
            support::http::wait_for_routes(&mounted.routes, 10_usize).await,
            "会话插件注册列出、查询、读取消息、删除，v1 与 v2 各一份"
        );
        assert_eq!(
            mounted.routes.len(),
            10_usize,
            "归档插件自己不注册端点（with_archive = {with_archive}）"
        );
        for (method, path) in [DELETE_V1, DELETE_V2] {
            assert!(
                mounted.routes.router(method, path).is_some(),
                "{path} was not registered by the session plugin"
            );
        }
        // 归档插件不在场时，删除端点直接走会话服务自己的删除管线，结果相同。
        let id = create(&mounted.root).await;
        let path = format!("/api/v1/session/{id}");
        let (status, body) = call(&mounted.routes, DELETE_V1, &path, None).await;
        assert_eq!(status, 200_u16, "{body}");
        assert_eq!(body, serde_json::json!(true), "{body}");
        let (status, _) = call(&mounted.routes, GET_V2, &path, None).await;
        assert_eq!(status, 404_u16, "the deleted session should be gone");
    }
}

#[tokio::test]
async fn the_plugin_publishes_its_service_without_http() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start_with(
        dir.path(),
        Options {
            without_http: true,
            ..Default::default()
        },
    )
    .await;

    // HTTP 服务可选：没有它时插件照常启动并发布服务，只是不注册端点。
    assert!(
        mounted
            .root
            .service_snapshot::<SessionArchiveService>()
            .is_ok()
    );
    assert!(mounted.routes.is_empty());
}

#[tokio::test]
async fn sibling_plugins_follow_the_republished_session() {
    use codeagent_plugin_session_management::codeagent::session_worktree::SessionWorktree;

    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let root = &mounted.root;
    let worktree = root
        .plugin(SessionWorktree, Some(mounted.session_plugin.clone()))
        .await
        .unwrap();
    let original = root.service_snapshot::<SessionService>().unwrap();
    let session = root.registry().fibers_of::<SessionPlugin>().pop().unwrap();
    session.dispose().await.unwrap();
    let replacement = root
        .plugin(
            mounted.session_plugin.clone(),
            support::test_config(dir.path()),
        )
        .await
        .unwrap();
    for fiber in [replacement, mounted.archive_fiber(), worktree] {
        assert_eq!(fiber.ready().await.unwrap().state, FiberState::Active);
    }
    let current = root.service_snapshot::<SessionService>().unwrap();
    assert!(!Arc::ptr_eq(&original, &current));
    let id = create_with_message(root).await;
    let archive = mounted.archive();
    let guard = archive.api.protect_from_cleanup(&id).unwrap();
    close(root, &id).await;
    mounted.backend.touch(&id, UPDATED_AT_MS);
    let result = archive.api.cleanup_expired_sessions(Duration::ZERO).await;
    assert_eq!((result.messages, result.errors), (0, 0));
    drop(guard);
    let result = archive.api.cleanup_expired_sessions(Duration::ZERO).await;
    assert_eq!((result.messages, result.errors), (1, 0));
}

#[tokio::test]
async fn sibling_plugins_reject_a_session_from_another_runtime() {
    use codeagent_plugin_session_management::codeagent::session_worktree::SessionWorktree;
    use cordis_plugin_sdk::LifecycleError;
    use cordis_plugin_sdk::sdk::PluginError;

    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let other = Mounted::start(first.path()).await;
    let local = Mounted::start_with(
        second.path(),
        Options {
            without_archive: true,
            ..Default::default()
        },
    )
    .await;
    let archive = local
        .root
        .plugin(
            SessionArchivePlugin(other.session_plugin.clone()),
            SessionArchiveConfig::default(),
        )
        .await;
    let worktree = local
        .root
        .plugin(SessionWorktree, Some(other.session_plugin.clone()))
        .await;
    for result in [archive, worktree] {
        let Err(PluginError::Lifecycle(LifecycleError::ActivationFailed(failure))) = result else {
            panic!("expected activation failure for a different session instance");
        };
        assert!(
            failure
                .cause
                .to_string()
                .contains("different session instance")
        );
    }
}

#[tokio::test]
async fn the_plugin_waits_for_its_required_services() {
    let (runtime, root) = support::runtime();
    let fiber = root
        .plugin(
            SessionArchivePlugin(SessionPlugin::default()),
            SessionArchiveConfig::default(),
        )
        .await
        .unwrap();

    // 会话服务与标签服务都是必需依赖：缺席时插件不启动，保持等待。
    assert_eq!(fiber.ready().await.unwrap().state, FiberState::Pending);
    drop(fiber);
    drop(root);
    drop(runtime);
}

/// 发布标题服务替身的插件。
struct FakeTitlePlugin {
    config: FakeTitleConfig,
}

impl Plugin for FakeTitlePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.session-archive.fake-titles"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<SessionService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let sessions = ctx
            .service_snapshot::<SessionService>()
            .map_err(std::io::Error::other)?;
        ctx.provide(Arc::new(SessionMetaTitleService {
            api: Box::new(FakeTitles {
                sessions,
                waits: Arc::clone(&self.config.waits),
                delay: self.config.delay,
            }),
        }))
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// 标题服务替身：记录收到的等待调用（含等待开始时会话是否存在），再按 `delay` 停顿。
struct FakeTitles {
    sessions: Arc<SessionService>,
    waits: Arc<Mutex<Vec<(String, Duration, bool)>>>,
    delay: Duration,
}

impl SessionMetaTitleApi for FakeTitles {
    fn get_title<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<String>, MetaError>> {
        Box::pin(async move { Ok(None) })
    }

    fn save_custom_title<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _title: &'a str,
        _source: TitleSource,
        _full_path: Option<std::path::PathBuf>,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(async move { Ok(()) })
    }

    fn wait_pending_title<'a>(
        &'a self,
        session_id: &'a SessionId,
        timeout: Duration,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let present = self.sessions.api.get_session(session_id).await.is_ok();
            self.waits
                .lock()
                .expect("waits lock")
                .push((session_id.to_string(), timeout, present));
            tokio::time::sleep(self.delay).await;
        })
    }
}

/// 等到会话被删除；超时返回 `false`。
async fn wait_removed(root: &Context, id: &SessionId) -> bool {
    for _ in 0..200_u32 {
        if matches!(get(root, id).await, Err(SessionError::NotFound)) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10_u64)).await;
    }
    false
}

/// 按给定的保留天数装配，并返回一个修改时间很早的会话和假配置服务。
async fn mount_with_period(
    dir: &Path,
    days: Option<i64>,
) -> (Mounted, SessionId, Arc<FakeSettings>) {
    let settings = FakeSettings::with_period(days);
    let mounted = Mounted::start_with(
        dir,
        Options {
            settings: Some(Arc::clone(&settings)),
            cleanup_interval: TICK,
            ..Default::default()
        },
    )
    .await;
    let expired = create_with_message(&mounted.root).await;
    close(&mounted.root, &expired).await;
    mounted.backend.touch(&expired, UPDATED_AT_MS);
    (mounted, expired, settings)
}

/// 清理默认关闭：配置里没有 `cleanupPeriodDays` 时，过期的会话在多个周期后仍然保留。
#[tokio::test]
async fn cleanup_is_off_until_a_period_is_configured() {
    let dir = tempfile::tempdir().unwrap();
    let (mounted, expired, _settings) = mount_with_period(dir.path(), None).await;

    mounted.wait_ticks(5).await;

    assert!(
        get(&mounted.root, &expired).await.is_ok(),
        "未配置保留天数时不清理"
    );
}

/// 配置为 `0` 同样是关闭。
#[tokio::test]
async fn a_configured_zero_keeps_the_cleanup_off() {
    let dir = tempfile::tempdir().unwrap();
    let (mounted, expired, _settings) = mount_with_period(dir.path(), Some(0)).await;

    mounted.wait_ticks(5).await;

    assert!(
        get(&mounted.root, &expired).await.is_ok(),
        "配置为 0 时不清理"
    );
}

/// 配置了正整数 `cleanupPeriodDays` 才启用：启动后的第一次触发就删除过期会话，近期的会话
/// 保留；配置项按整数声明，拥有者是本插件。
#[tokio::test]
async fn a_positive_period_enables_the_periodic_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let (mounted, expired, settings) = mount_with_period(dir.path(), Some(1)).await;
    let recent = create_with_message(&mounted.root).await;
    // 内存后端不给新建会话记修改时间：显式标成刚刚修改过。
    let now_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    mounted.backend.touch(&recent, now_ms);

    assert!(
        wait_removed(&mounted.root, &expired).await,
        "配置了保留天数后，过期会话在第一次触发时被删除"
    );
    assert!(
        get(&mounted.root, &recent).await.is_ok(),
        "修改时间在保留期内的会话不被删除"
    );
    // 同一个注册表里还有会话插件声明的字段，这里只关心清理配置项在列。
    assert!(
        settings.declared().contains(&(
            SETTINGS_OWNER.to_owned(),
            CLEANUP_PERIOD_KEY.to_owned(),
            FieldType::Integer
        )),
        "清理配置项要声明给配置服务，否则读取结果里没有它"
    );
}

/// 配置在下一个周期生效：把配置改回 `0` 后不再删除，再改成正值后恢复。
#[tokio::test]
async fn cleanup_follows_config_changes_on_the_next_tick() {
    let dir = tempfile::tempdir().unwrap();
    let (mounted, first, settings) = mount_with_period(dir.path(), Some(1)).await;
    assert!(
        wait_removed(&mounted.root, &first).await,
        "先确认清理在运行"
    );

    settings.set_period(Some(0));
    let kept = create_with_message(&mounted.root).await;
    close(&mounted.root, &kept).await;
    mounted.backend.touch(&kept, UPDATED_AT_MS);
    mounted.wait_ticks(5).await;
    assert!(
        get(&mounted.root, &kept).await.is_ok(),
        "配置改回 0 后不再清理"
    );

    settings.set_period(Some(1));
    assert!(
        wait_removed(&mounted.root, &kept).await,
        "配置改回正值后，下一个周期恢复清理"
    );
}

/// 插件停止后定时清理随之停止。
#[tokio::test]
async fn the_periodic_cleanup_stops_with_the_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let (mounted, first, _settings) = mount_with_period(dir.path(), Some(1)).await;
    assert!(
        wait_removed(&mounted.root, &first).await,
        "先确认清理在运行"
    );

    mounted.archive_fiber().dispose().await.unwrap();
    let kept = create_with_message(&mounted.root).await;
    close(&mounted.root, &kept).await;
    mounted.backend.touch(&kept, UPDATED_AT_MS);
    mounted.wait_ticks(5).await;

    assert!(
        get(&mounted.root, &kept).await.is_ok(),
        "插件停止后不再有定时清理"
    );
}

#[tokio::test]
async fn cleanup_skips_a_live_session_even_if_its_transcript_is_old() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let active = create_with_message(&mounted.root).await;
    mounted.backend.touch(&active, UPDATED_AT_MS);
    let result = mounted
        .archive()
        .api
        .cleanup_expired_sessions(Duration::ZERO)
        .await;
    assert_eq!((result.messages, result.errors), (0, 0));
    assert!(get(&mounted.root, &active).await.is_ok());
    close(&mounted.root, &active).await;
    let result = mounted
        .archive()
        .api
        .cleanup_expired_sessions(Duration::ZERO)
        .await;
    assert_eq!((result.messages, result.errors), (1, 0));
}

#[tokio::test]
async fn cleanup_waits_for_last_background_writer_and_leaves_other_sessions_independent() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let active = create_with_message(&mounted.root).await;
    let other = create_with_message(&mounted.root).await;
    let archive_service = mounted.root.get::<SessionArchiveService>().unwrap();
    let mut jobs = (0..32)
        .map(|_| {
            archive_service
                .call(|archive, _| archive.api.protect_from_cleanup(&active))
                .unwrap()
                .unwrap()
        })
        .collect::<Vec<_>>();
    for id in [&active, &other] {
        close(&mounted.root, id).await;
        mounted.backend.touch(id, UPDATED_AT_MS);
    }
    let archive = mounted.archive();
    let result = archive.api.cleanup_expired_sessions(Duration::ZERO).await;
    assert_eq!((result.messages, result.errors), (1, 0));
    assert!(get(&mounted.root, &active).await.is_ok());
    assert!(matches!(
        get(&mounted.root, &other).await,
        Err(SessionError::NotFound)
    ));
    jobs.truncate(1);
    // 归档组件换代后，旧作业仍由同一会话实例保护。
    mounted.archive_fiber().dispose().await.unwrap();
    let replacement = mounted
        .root
        .plugin(
            SessionArchivePlugin(mounted.session_plugin.clone()),
            SessionArchiveConfig::default(),
        )
        .await
        .unwrap();
    assert_eq!(replacement.ready().await.unwrap().state, FiberState::Active);
    let archive = mounted.archive();
    let result = archive.api.cleanup_expired_sessions(Duration::ZERO).await;
    assert_eq!((result.messages, result.errors), (0, 0));
    drop(jobs);
    let result = archive.api.cleanup_expired_sessions(Duration::ZERO).await;
    assert_eq!((result.messages, result.errors), (1, 0));
    assert!(matches!(
        get(&mounted.root, &active).await,
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn cleanup_rechecks_recovery_after_scan_and_retains_on_unavailable_journal() {
    use agent_runtime_contracts::execution_and_scheduling::{
        RecoveryKey, RecoveryOperation, RecoveryReceipt, RunAgentRequest, SubmissionId,
    };
    use agent_runtime_contracts::services::execution_and_scheduling::{
        AgentRecoveryApi, AgentRecoveryService, RecoveryError,
    };
    use std::collections::VecDeque;
    struct Journal(Mutex<VecDeque<Result<bool, RecoveryError>>>);
    impl AgentRecoveryApi for Journal {
        fn admit(
            &self,
            _: &RunAgentRequest,
            _: &SubmissionId,
            _: Option<&str>,
            _: bool,
            _: Option<&RecoveryKey>,
        ) -> Result<RecoveryKey, RecoveryError> {
            unreachable!()
        }
        fn owned(
            &self,
            _: &SessionId,
            _: &SubmissionId,
        ) -> Result<Option<RecoveryKey>, RecoveryError> {
            unreachable!()
        }
        fn apply(&self, _: RecoveryOperation) -> Result<RecoveryReceipt, RecoveryError> {
            unreachable!()
        }
        fn protects(&self, _: &SessionId) -> Result<bool, RecoveryError> {
            self.0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected recovery query")
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal(Mutex::new(VecDeque::from([
        Ok(false),
        Ok(true),
        Err(RecoveryError::Unavailable),
        Ok(true),
        Ok(false),
        Ok(false),
    ])));
    let recovery = Arc::new(AgentRecoveryService {
        api: Box::new(journal),
    });
    let mounted = Mounted::start_with(
        dir.path(),
        Options {
            recovery: Some(recovery),
            ..Default::default()
        },
    )
    .await;
    let id = create_with_message(&mounted.root).await;
    close(&mounted.root, &id).await;
    mounted.backend.touch(&id, UPDATED_AT_MS);
    let archive = mounted.archive();
    for _ in 0..3 {
        let result = archive.api.cleanup_expired_sessions(Duration::ZERO).await;
        assert_eq!((result.messages, result.errors), (0, 0));
        assert!(get(&mounted.root, &id).await.is_ok());
    }
    let result = archive.api.cleanup_expired_sessions(Duration::ZERO).await;
    assert_eq!((result.messages, result.errors), (1, 0));
}
