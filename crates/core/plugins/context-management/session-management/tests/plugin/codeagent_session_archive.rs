//! `session-archive` 的业务与装配测试：在真实栈（transcript + 内存后端 + session-meta + session +
//! session-meta-tag + session-archive）上验证归档即写入 `archived` 标签、列表默认过滤归档会话、
//! 会话响应带归档时间、删除编排与删除报告、过期清理，以及删除前等待在途的标题生成。
//!
//! `DELETE` 端点的 HTTP 行为在 `http` 模块里验证；这里只验证端点归属与归档时间的线上形状。

use super::support;
use super::support::http::call;
use agent_plugin_http::Method;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::session_meta_title::SessionMetaTitle;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_archive::SessionArchivePlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_tag::SessionMetaTagPlugin;
use context_management_contracts::session::service::{
    SessionArchiveService, SessionMetaService, SessionMetaTitleService, SessionService,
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

/// 装配好的真实栈，以及记录路由的假 HTTP 服务。
struct Mounted {
    // 运行时随装配结果一起存活到测试结束。
    _runtime: Runtime,
    root: Context,
    backend: support::InMemoryBackend,
    routes: support::http::RecordedRoutes,
    _fibers: Vec<FiberHandle>,
}

impl Mounted {
    async fn start(dir: &Path) -> Self {
        Self::start_with(dir, None, true, true).await
    }

    /// `titles` 为 `Some` 时不挂真实的标题插件，改由替身发布标题服务；`with_archive` 为假时
    /// 不挂载归档插件；`with_http` 为假时不挂 HTTP 服务。
    async fn start_with(
        dir: &Path,
        titles: Option<FakeTitleConfig>,
        with_archive: bool,
        with_http: bool,
    ) -> Self {
        let (runtime, root) = support::runtime();
        let routes = support::http::RecordedRoutes::default();
        let backend = support::InMemoryBackend::new();
        let mut fibers = Vec::new();
        if with_http {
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
        fibers.push(
            root.plugin(SessionPlugin, support::test_config(dir))
                .await
                .unwrap(),
        );
        fibers.push(root.plugin(SessionMetaTagPlugin, ()).await.unwrap());
        if let Some(config) = titles {
            fibers.push(root.plugin(FakeTitlePlugin { config }, ()).await.unwrap());
        }
        if with_archive {
            fibers.push(root.plugin(SessionArchivePlugin, ()).await.unwrap());
            assert_eq!(
                fibers.last().unwrap().ready().await.unwrap().state,
                FiberState::Active
            );
        }
        Self {
            _runtime: runtime,
            root,
            backend,
            routes,
            _fibers: fibers,
        }
    }

    fn archive(&self) -> Arc<SessionArchiveService> {
        self.root
            .service_snapshot::<SessionArchiveService>()
            .unwrap()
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
    }
}

#[tokio::test]
async fn archiving_hides_the_session_by_default_and_stamps_the_archive_time() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let id = create(&mounted.root).await;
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

#[tokio::test]
async fn deleting_a_session_reports_the_removed_transcript_and_a_repeat_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let id = create(&mounted.root).await;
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
    let older = create(&mounted.root).await;
    let newer = create(&mounted.root).await;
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
        Some(FakeTitleConfig {
            waits: Arc::clone(&waits),
            delay: Duration::from_millis(100_u64),
        }),
        true,
        true,
    )
    .await;
    let id = create(&mounted.root).await;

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
async fn the_delete_endpoint_belongs_to_the_archive_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let with_archive = Mounted::start_with(dir.path(), None, true, true).await;
    assert!(
        support::http::wait_for_routes(&with_archive.routes, 8_usize).await,
        "会话端点 6 个与删除端点 2 个都应注册完"
    );
    assert!(
        with_archive
            .routes
            .router(DELETE_V1.0.clone(), DELETE_V1.1)
            .is_some()
    );
    assert!(
        with_archive
            .routes
            .router(DELETE_V2.0.clone(), DELETE_V2.1)
            .is_some()
    );

    let dir = tempfile::tempdir().unwrap();
    let without_archive = Mounted::start_with(dir.path(), None, false, true).await;
    assert!(
        support::http::wait_for_routes(&without_archive.routes, 6_usize).await,
        "会话插件只注册列出、查询、读取消息"
    );
    assert_eq!(without_archive.routes.len(), 6_usize);
    assert!(
        without_archive
            .routes
            .router(DELETE_V1.0.clone(), DELETE_V1.1)
            .is_none(),
        "没有归档插件时没有删除端点"
    );
}

#[tokio::test]
async fn the_plugin_publishes_its_service_without_http() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start_with(dir.path(), None, true, false).await;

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
async fn the_plugin_waits_for_its_required_services() {
    let (runtime, root) = support::runtime();
    let fiber = root.plugin(SessionArchivePlugin, ()).await.unwrap();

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
