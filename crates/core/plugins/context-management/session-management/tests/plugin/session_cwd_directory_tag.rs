//! 工作目录切换后的事实目录标签回归：真实挂载事件作用域、公开事件记录器、会话 / 会话元数据 /
//! `session-meta-cwd`，切到 B 后写一条元数据，断言公开事件投递到 B 工作区且目录标签为 B。

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::support;
use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::JsonlStoreConfig;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_cwd::SessionMetaCwdPlugin;
use codeagent_plugin_session_management::plugin::codeagent::transcript_jsonl::TranscriptJsonl;
use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent;
use context_management_contracts::session::service::{
    SessionMetaCwdService, SessionMetaService, SessionService,
};
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::session::session_meta::{
    MetaValue, SessionMetaUpdatedPayload, SetSessionMetaParams,
};
use context_management_contracts::{EventEnvelope, SessionId, session_facts_tags};
use cordis_plugin_sdk::{
    Context, Event as _, FiberHandle, InjectSpec, PluginRunContext, PreparedPlugin, Runtime,
    sdk::FunctionPlugin,
};
use core_contracts::sse_event::EventAppendError;
use core_runtime_services::event_scopes::{
    EventScopeRegistry, EventScopesService, normalize_workspace,
};
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, PublicEventMappingRegistrar, PublicEventMappingService,
    PublicEventPublisher,
};
use serde_json::json;
use tokio::runtime::Handle;

const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

/// 一条公开事件记录：接收工作区在读侧解析，信封保留原样用于断言标签与载荷。
struct RecordedEvent {
    workspace: Option<String>,
    envelope: EventEnvelope<serde_json::Value>,
}

type RecordedEvents = Arc<Mutex<Vec<RecordedEvent>>>;

/// 记录公开事件的发布口：按会话作用域解析接收工作区，与生产发布器的路由口径一致。
struct RecordingPublisher {
    scopes: Arc<dyn EventScopeRegistry>,
    recorded: RecordedEvents,
}

impl PublicEventPublisher for RecordingPublisher {
    fn publish_envelope<'a>(
        &'a self,
        envelope: EventEnvelope<serde_json::Value>,
        _delivery: EventDelivery,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        let workspace = envelope
            .session_id
            .as_deref()
            .and_then(|session| self.scopes.session(session))
            .and_then(|binding| binding.origin().workspace.clone());
        Box::pin(async move {
            self.recorded.lock().unwrap().push(RecordedEvent {
                workspace,
                envelope,
            });
            Ok(())
        })
    }
}

/// 订阅登记器：把领域插件登记的映射接到记录用发布口。
struct RecordingRegistrar {
    publisher: Arc<dyn PublicEventPublisher>,
}

impl PublicEventMappingRegistrar for RecordingRegistrar {
    fn register(
        &self,
        context: &PluginRunContext,
        mappings: Vec<ErasedMapping>,
    ) -> std::io::Result<()> {
        for mapping in mappings {
            mapping.subscribe(context, &self.publisher)?;
        }
        Ok(())
    }
}

/// 挂一个提供 `PublicEventMappingService` 的测试插件，必须在会话插件装配前完成。
async fn mount_public_event_recorder(
    ctx: &Context,
    scopes: Arc<dyn EventScopeRegistry>,
) -> (FiberHandle, RecordedEvents) {
    let recorded: RecordedEvents = Default::default();
    let publisher: Arc<dyn PublicEventPublisher> = Arc::new(RecordingPublisher {
        scopes,
        recorded: Arc::clone(&recorded),
    });
    let registrar = RecordingRegistrar { publisher };
    let fiber = ctx
        .plugin(
            FunctionPlugin::new(
                "test.session-public-event-recorder",
                move |run: PluginRunContext, registrar: Arc<RecordingRegistrar>| async move {
                    let registrar: Arc<dyn PublicEventMappingRegistrar> = registrar;
                    run.provide(Arc::new(PublicEventMappingService(registrar)))
                        .map_err(std::io::Error::other)?;
                    Ok::<(), std::io::Error>(())
                },
            )
            .inject(InjectSpec::none()),
            registrar,
        )
        .await
        .unwrap();
    (fiber, recorded)
}

/// 等待指定类型的公开事件出现；超时返回 `None`。
async fn updated_event(recorded: &RecordedEvents, session: &SessionId) -> Option<RecordedEvent> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            {
                let mut records = recorded.lock().unwrap();
                if let Some(index) = records.iter().position(|record| {
                    record.envelope.r#type == SessionMetaUpdatedEvent::NAME
                        && record.envelope.session_id.as_deref() == Some(session.as_str())
                }) {
                    return Some(records.swap_remove(index));
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .ok()
    .flatten()
}

#[tokio::test]
async fn cwd_change_updates_session_updated_directory_tag_and_workspace() {
    let home = tempfile::tempdir().unwrap();
    let from = home.path().join("from");
    let to = home.path().join("to");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();

    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let mut fibers = Vec::new();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(EventScopesPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    let scopes = ctx
        .service_snapshot::<EventScopesService>()
        .unwrap()
        .0
        .clone();
    let (recorder, recorded) = mount_public_event_recorder(&ctx, scopes).await;
    fibers.push(recorder);
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(TranscriptJsonl, JsonlStoreConfig::new(home.path())).unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(
                SessionMetaPlugin,
                SessionMetaConfig {
                    db_path: Some(home.path().join("session_meta.db")),
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(SessionPlugin, support::test_config(home.path())).unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );

    let sessions = ctx.service_snapshot::<SessionService>().unwrap();
    let session_id = SessionId::from(SESSION);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            cwd: Some(from.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    sessions
        .api
        .append_message(&session_id, support::user_message("m1", "hello"), None)
        .await
        .unwrap();

    let cwd = ctx.service_snapshot::<SessionMetaCwdService>().unwrap();
    let change = cwd
        .api
        .set_cwd(&session_id, to.clone(), Some(true))
        .await
        .unwrap();
    assert_eq!(change.directory, to);
    recorded.lock().unwrap().clear();

    let meta = ctx.service_snapshot::<SessionMetaService>().unwrap();
    meta.api
        .set_session_meta(SetSessionMetaParams {
            session_id: session_id.clone(),
            plugin_name: "test".to_owned(),
            name: "note".to_owned(),
            value: json!("switched"),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .unwrap();

    let event = updated_event(&recorded, &session_id)
        .await
        .expect("metadata update should publish a session.updated envelope");
    let to_text = to.to_string_lossy().into_owned();
    assert_eq!(
        event.workspace,
        Some(normalize_workspace(&to_text).unwrap()),
        "event should be delivered to the switched workspace"
    );
    let tags = event.envelope.meta.tags.expect("facts tags are attached");
    assert_eq!(
        tags.get(session_facts_tags::DIRECTORY).map(String::as_str),
        Some(to_text.as_str()),
        "directory tag should carry the switched directory"
    );
    let payload: SessionMetaUpdatedPayload =
        serde_json::from_value(event.envelope.properties).unwrap();
    assert!(payload.changed_entries.iter().any(|entry| {
        entry.plugin_name == "test"
            && entry.name == "note"
            && entry.value == Some(MetaValue::String("switched".to_owned()))
    }));

    for fiber in fibers.into_iter().rev() {
        let _ = fiber.dispose().await;
    }
}
