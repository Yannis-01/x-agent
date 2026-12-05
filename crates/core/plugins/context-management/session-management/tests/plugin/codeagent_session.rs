//! `session` / `session-meta` 的 Cordis 适配器端到端测试：真实运行时挂载真实插件，
//! 覆盖 `session.created` → `session.meta.create` 初值、`state_restored` → 逐条重放与
//! `session.meta.resume`、活动事件驱动的租约计数，以及空闲扫描任务回收会话。

use super::support;
use codeagent_plugin_session_management::ContextServiceSnapshot;

use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::session::codec::init_entry;
use codeagent_plugin_session_management::codeagent::session::config::SessionConfig;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::service::session_meta::{
    SessionMetaChangePreEvent, SessionMetaCreateEvent, SessionMetaResumeEvent, SessionMetaService,
};
use context_management_contracts::session::service::{
    SessionActivityStartedEvent, SessionActivityStoppedEvent, SessionClosedEvent, SessionService,
};
use context_management_contracts::session::session::{
    CreateSessionParams, SessionActivityPayload, SessionActivityReason, SessionError,
};
use context_management_contracts::session::session_meta::{
    MetaChangePayload, MetaCreatePayload, MetaResumePayload, SetSessionMetaParams,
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

/// 业务领域插件：在 `session.meta.create` 里写初值，并记录 create / resume / closed。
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
        ctx.on(Listener::<SessionMetaCreateEvent>::mapper(
            move |_ctx, payload: MetaCreatePayload| {
                let meta = meta.clone();
                let seen = created_seen.clone();
                async move {
                    let _ = meta
                        .api
                        .set_session_meta(SetSessionMetaParams {
                            session_id: payload.session_id.clone(),
                            plugin_name: "session-meta-title".to_owned(),
                            name: "custom_title".to_owned(),
                            value: json!("initial"),
                            operation_id: None,
                            expected_revision: None,
                            expected_metadata_projection_revision: None,
                        })
                        .await;
                    seen.lock().unwrap().push("create".to_string());
                    Ok(payload)
                }
            },
        )
        .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        let resume_seen = self.seen.clone();
        ctx.on(Listener::<SessionMetaResumeEvent>::new(
            move |_ctx, _payload: MetaResumePayload| {
                let seen = resume_seen.clone();
                async move {
                    seen.lock().unwrap().push("resume".to_string());
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))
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

/// 业务领域插件：把 `ai_title` 在 `session.meta.change.pre` 上改写为 `modified`。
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
pub(super) async fn mount_all_with_http(
    dir: &Path,
    config: SessionConfig,
    http: Option<support::http::RecordedRoutes>,
) -> (Runtime, Vec<FiberHandle>, Arc<Mutex<Vec<String>>>) {
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let mut fibers = Vec::new();
    if let Some(routes) = http {
        fibers.push(
            ctx.spawn(PreparedPlugin::prepare(
                support::http::FakeHttpPlugin { routes },
                (),
            )
            .unwrap())
            .await
            .unwrap(),
        );
    }
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
            .await
            .unwrap(),
    );
    ctx.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .register_store(Box::new(support::InMemoryBackend::new()))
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
    (runtime, fibers, seen)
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
    service.api.close_session(&sid).await.unwrap();
    wait_until(|| seen.lock().unwrap().iter().any(|event| event == "closed")).await;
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
        .create_transcripts(&sid, dir.path())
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
        .open_session(&sid, None)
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

#[tokio::test]
async fn activity_events_drive_leases_through_cordis() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, fibers, _) = mount_all(dir.path(), support::test_config(dir.path())).await;
    let service = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    let sid = service
        .api
        .create_session(CreateSessionParams::default())
        .await
        .unwrap()
        .context
        .session_id;
    runtime
        .context()
        .emit::<SessionActivityStartedEvent>(SessionActivityPayload {
            session_id: sid.clone(),
            reason: SessionActivityReason::ToolExec,
        })
        .unwrap();
    let report = service.api.close_session(&sid).await.unwrap();
    assert!(!report.disposed);
    runtime
        .context()
        .emit::<SessionActivityStoppedEvent>(SessionActivityPayload {
            session_id: sid.clone(),
            reason: SessionActivityReason::ToolExec,
        })
        .unwrap();
    assert!(service.api.close_session(&sid).await.unwrap().disposed);
    for fiber in fibers.into_iter().rev() {
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn idle_sweeper_reclaims_idle_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = support::test_config(dir.path());
    config.idle_timeout = Duration::from_millis(500);
    config.sweep_interval = Duration::from_millis(50);
    let (runtime, fibers, _) = mount_all(dir.path(), config).await;
    let service = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    let sid = service
        .api
        .create_session(CreateSessionParams::default())
        .await
        .unwrap()
        .context
        .session_id;
    wait_until(|| matches!(service.api.get_cwd(&sid), Err(SessionError::NotFound))).await;
    for fiber in fibers.into_iter().rev() {
        fiber.dispose().await.unwrap();
    }
}
