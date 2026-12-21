//! `session` / `session-meta` 的 Cordis 适配器端到端测试：真实运行时挂载真实插件，
//! 覆盖 `session-management/session/created` → `session-management/session-meta/create` 初值、`session-management/session/state-restored` → 逐条重放与
//! `session-management/session-meta/resume`。

use super::support;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::unpack;

use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::session::codec::init_entry;
use codeagent_plugin_session_management::codeagent::session::config::SessionConfig;
use codeagent_plugin_session_management::codeagent::session_meta::SESSION_METADATA_PLUGIN;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_archive::{
    SessionArchiveConfig, SessionArchivePlugin,
};
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_tag::SessionMetaTagPlugin;
use context_management_contracts::EventEnvelope;
use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::service::session_meta::{
    SessionMetaChangePreEvent, SessionMetaCreateEvent, SessionMetaResumeEvent, SessionMetaService,
};
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::session::session_meta::{
    MetaChangePayload, MetaCreatePayload, SetSessionMetaParams,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::{
    EntryBase, EntryInput, MetadataChangedEntry, MetadataEventSource,
};
use cordis_plugin_sdk::{
    FiberHandle, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, PreparedPlugin,
    Runtime,
};
use core_contracts::SessionId;
use serde_json::json;
use tokio::runtime::Handle;

/// 业务领域插件：在 `session-management/session-meta/create` 里写初值，并记录 create / resume / closed。
struct TitleSeeder {
    seen: Arc<Mutex<Vec<String>>>,
}

impl Plugin for TitleSeeder {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.title-seeder"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<SessionMetaService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let meta = ctx
            .service_snapshot::<SessionMetaService>()
            .map_err(std::io::Error::other)?;
        let created_seen = self.seen.clone();
        // `session-management/session-meta/create` 是普通 emit 事件（`Output = ()`），不是 waterfall，用 `new`
        // 注册；`mapper` 只用于有决策输出的事件。
        ctx.on(Listener::<SessionMetaCreateEvent>::new(
            move |_ctx, envelope: EventEnvelope<MetaCreatePayload>| {
                let (session_id, _) = unpack(envelope);
                let meta = meta.clone();
                let seen = created_seen.clone();
                async move {
                    let _ = meta
                        .api
                        .set_session_meta(SetSessionMetaParams {
                            session_id: session_id.clone(),
                            plugin_name: "session-meta-title".to_owned(),
                            name: "custom_title".to_owned(),
                            value: json!("initial"),
                            operation_id: None,
                            expected_revision: None,
                            expected_metadata_projection_revision: None,
                        })
                        .await;
                    seen.lock().unwrap().push("create".to_string());
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        let resume_seen = self.seen.clone();
        ctx.on(
            Listener::<SessionMetaResumeEvent>::new(move |_ctx, _envelope| {
                let seen = resume_seen.clone();
                async move {
                    seen.lock().unwrap().push("resume".to_string());
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
        let closed_seen = self.seen.clone();
        ctx.on(Listener::<SessionClosedEvent>::new(move |_ctx, _payload| {
            let seen = closed_seen.clone();
            async move {
                seen.lock().unwrap().push("closed".to_string());
                Ok(())
            }
        })
        .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// 业务领域插件：把 `ai_title` 在 `pre/session-meta-change` 上改写为 `modified`。
struct TitleModifier;

impl Plugin for TitleModifier {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.title-modifier"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.on(Listener::<SessionMetaChangePreEvent>::mapper(
            |_ctx, mut payload: MetaChangePayload| async move {
                if payload.name == "ai_title" {
                    payload.value = json!("modified");
                }
                Ok(payload)
            },
        )
        .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

pub(super) async fn mount_all(
    dir: &Path,
    config: SessionConfig,
) -> (Runtime, Vec<FiberHandle>, Arc<Mutex<Vec<String>>>) {
    mount_all_with_http(dir, config, None).await
}

/// 同 [`mount_all`]，可选择先挂载记录路由的假 HTTP 服务，用于验证插件注册的端点。
/// 标签与归档插件在会话插件之后挂载：`session.update` 的标签与归档、删除会话前的编排都经它们。
pub(super) async fn mount_all_with_http(
    dir: &Path,
    config: SessionConfig,
    http: Option<support::http::RecordedRoutes>,
) -> (Runtime, Vec<FiberHandle>, Arc<Mutex<Vec<String>>>) {
    let (runtime, fibers, seen, _) = mount_all_with_http_and_backend(dir, config, http).await;
    (runtime, fibers, seen)
}

/// 同 [`mount_all_with_http`]，同时返回内存转录后端的句柄，供需要布置子代理转录的用例使用。
pub(super) async fn mount_all_with_http_and_backend(
    dir: &Path,
    config: SessionConfig,
    http: Option<support::http::RecordedRoutes>,
) -> (
    Runtime,
    Vec<FiberHandle>,
    Arc<Mutex<Vec<String>>>,
    support::InMemoryBackend,
) {
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let mut fibers = Vec::new();
    if let Some(routes) = http {
        fibers.push(
            ctx.spawn(
                PreparedPlugin::prepare(support::http::FakeHttpPlugin { routes }, ()).unwrap(),
            )
            .await
            .unwrap(),
        );
    }
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
            .await
            .unwrap(),
    );
    let backend = support::InMemoryBackend::new();
    ctx.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .register_store(Box::new(backend.clone()))
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(
                SessionMetaPlugin,
                SessionMetaConfig {
                    db_path: Some(dir.join("session_meta.db")),
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(TitleSeeder { seen: seen.clone() }, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionPlugin, config).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionMetaTagPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(SessionArchivePlugin, SessionArchiveConfig::default()).unwrap(),
        )
        .await
        .unwrap(),
    );
    (runtime, fibers, seen, backend)
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn created_sessions_reach_session_meta_through_the_create_waterfall() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, fibers, seen) = mount_all(dir.path(), support::test_config(dir.path())).await;
    let service = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    let meta = runtime
        .context()
        .service_snapshot::<SessionMetaService>()
        .unwrap();
    let sid = service
        .api
        .create_session(CreateSessionParams::default())
        .await
        .unwrap()
        .context
        .session_id;
    wait_until(|| seen.lock().unwrap().iter().any(|event| event == "create")).await;
    assert_eq!(
        meta.api
            .get_session_meta(&sid, "session-meta-title", "custom_title")
            .await
            .unwrap(),
        Some(json!("initial"))
    );
    service.api.close_session(&sid, None).await.unwrap();
    wait_until(|| seen.lock().unwrap().iter().any(|event| event == "closed")).await;
    for fiber in fibers.into_iter().rev() {
        fiber.dispose().await.unwrap();
    }
}

/// SDV for create-request metadata persistence.
/// # Brief
/// Metadata given on session creation is stored as session-meta KV entries and is returned by the
/// session detail before any asynchronous create listener runs.
#[tokio::test]
async fn create_request_metadata_is_persisted_and_returned() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, fibers, _seen) = mount_all(dir.path(), support::test_config(dir.path())).await;
    let service = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    let meta = runtime
        .context()
        .service_snapshot::<SessionMetaService>()
        .unwrap();
    let mut params = context_management_contracts::session::session::CreateSessionParams::default();
    params.params.insert(
        "metadata".to_owned(),
        json!({
            "desktop_session_id": "desktop-1",
            "desktop_workspace_path": "C:/work",
            "count": 2,
            "nested": {"flag": true}
        }),
    );
    let sid = service
        .api
        .create_session(params)
        .await
        .unwrap()
        .context
        .session_id;
    let session = service.api.get_session(&sid).await.unwrap();
    assert_eq!(
        session.metadata.get("desktop_session_id"),
        Some(&json!("desktop-1"))
    );
    assert_eq!(
        session.metadata.get("desktop_workspace_path"),
        Some(&json!("C:/work"))
    );
    assert_eq!(session.metadata.get("count"), Some(&json!(2)));
    assert_eq!(session.metadata.get("nested"), Some(&json!({"flag": true})));
    assert_eq!(
        meta.api
            .get_session_meta(&sid, SESSION_METADATA_PLUGIN, "desktop_session_id")
            .await
            .unwrap(),
        Some(json!("desktop-1"))
    );
    service.api.close_session(&sid, None).await.unwrap();
    for fiber in fibers.into_iter().rev() {
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn restored_sessions_trigger_the_resume_event_and_change_pre_can_modify() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, mut fibers, seen) = mount_all(dir.path(), support::test_config(dir.path())).await;
    let ctx = runtime.context();
    let meta = ctx.service_snapshot::<SessionMetaService>().unwrap();
    let sid = SessionId::from("restored");
    ctx.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .create_transcripts(&sid, dir.path(), None)
        .await
        .unwrap();
    ctx.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .append_entry(
            &sid,
            init_entry(
                &sid,
                dir.path(),
                PermissionMode::Default,
                None,
                None,
                None,
                "2026-12-01T00:00:00.000Z",
            ),
            None,
            None,
        )
        .await
        .unwrap();
    // 模拟上一个进程写入的事实：本进程还没打开该会话，门闩不允许经 API 写入，
    // 这里直接追加 `MetadataChanged` 事件。
    ctx.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .append_entry(
            &sid,
            EntryInput::MetadataChanged(MetadataChangedEntry {
                base: EntryBase {
                    session_id: sid.as_str().to_owned(),
                },
                plugin_name: "session-meta-title".to_owned(),
                name: "ai_title".to_owned(),
                value: Some(json!("kept")),
                deleted: false,
                source: MetadataEventSource::Set,
                metadata_projection_revision: 1,
                expected_metadata_projection_revision: None,
            }),
            None,
            None,
        )
        .await
        .unwrap();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(TitleModifier, ()).unwrap())
            .await
            .unwrap(),
    );
    ctx.service_snapshot::<SessionService>()
        .unwrap()
        .api
        .open_session(&sid, None, None)
        .await
        .unwrap();
    wait_until(|| seen.lock().unwrap().iter().any(|event| event == "resume")).await;
    // 恢复只做投影，不再把持久化行当成业务写入：change.pre 不参与恢复。
    assert_eq!(
        meta.api
            .get_session_meta(&sid, "session-meta-title", "ai_title")
            .await
            .unwrap(),
        Some(json!("kept"))
    );
    // 运行期写入仍经 change.pre：订阅方把值改写为 modified。
    meta.api
        .set_session_meta(SetSessionMetaParams {
            session_id: sid.clone(),
            plugin_name: "session-meta-title".to_owned(),
            name: "ai_title".to_owned(),
            value: json!("live"),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .unwrap();
    assert_eq!(
        meta.api
            .get_session_meta(&sid, "session-meta-title", "ai_title")
            .await
            .unwrap(),
        Some(json!("modified"))
    );
    for fiber in fibers.into_iter().rev() {
        fiber.dispose().await.unwrap();
    }
}
