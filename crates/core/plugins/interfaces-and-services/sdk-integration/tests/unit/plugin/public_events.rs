//! 发布器信封路径的单元测试；由 `src/plugin/public_events.rs` 经 `#[path]` 挂入。
//!
//! 挂载真实的作用域目录、事件总线（临时账本）与公开事件适配器，直接驱动
//! `Publisher::publish_envelope`；另有一条经注册器映射的端到端用例，
//! 验证注册器形态与真实发布器的接线。

use super::*;
use crate::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use agent_event_journal::{EventJournal, EventView};
use codeagent_plugin_plugin_framework::EventScopesPlugin;
use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
use core_runtime_services::event_scopes::{
    EventScopesService, SessionVisibility, normalize_workspace,
};
use cordis_plugin_sdk::{Event, Runtime};
use serde_json::json;
use std::sync::Arc;

/// 测试事件：Args 就是统一信封（经注册器映射的端到端用例使用）。
struct EnvelopeEvent;

impl Event for EnvelopeEvent {
    const NAME: &'static str = "test.envelope.event";
    type Args = PublicEventEnvelope;
    type Output = ();
}

const ENVELOPE_TYPE: &str = "test.envelope.event";
const GLOBAL_TYPE: &str = "test.envelope.global";
const UUID: &str = "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21";
const INVALID_UUID: &str = "00000000-0000-0000-0000-000000000000";
const TIMESTAMP: &str = "2026-12-17T00:00:00.000Z";

fn envelope(
    event_type: &str,
    uuid: &str,
    session: Option<&str>,
    workspace: Option<&str>,
) -> PublicEventEnvelope {
    let mut envelope = PublicEventEnvelope::new(uuid, event_type, TIMESTAMP, json!({"value": 42}));
    envelope.visibility = EnvelopeVisibility::Public;
    envelope.session_id = session.map(str::to_owned);
    envelope.workspace = workspace.map(str::to_owned);
    envelope
}

/// 挂载作用域目录、事件总线（临时账本）与公开事件适配器。
async fn mount() -> (Runtime, Arc<EventJournal>, EventScopesService, SseEventBusService) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let scopes_plugin = context.plugin(EventScopesPlugin, ()).await.unwrap();
    scopes_plugin.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let bridge = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: PublicEventCatalog::default(),
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let adapters = context
        .plugin(PublicEventAdaptersPlugin, PublicEventAdapterConfig::default())
        .await
        .unwrap();
    adapters.ready().await.unwrap();
    let bus = context
        .get::<SseEventBusService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    bus.register_catalog(GLOBAL_TYPE, EventVisibility::WorkspaceOrProcess)
        .unwrap();
    (runtime, journal, scopes, bus)
}

fn workspace(tag: &str) -> String {
    normalize_workspace(
        &std::env::temp_dir()
            .join(format!("sse-envelope-publisher-{tag}"))
            .to_string_lossy(),
    )
    .unwrap()
}

/// 端到端：注册器映射 → 真实发布器 → 作用域绑定 → 总线账本。
#[tokio::test]
async fn declarative_mapping_publishes_envelope_end_to_end() {
    let (runtime, journal, scopes, _bus) = mount().await;
    let context = runtime.context();
    let registrar = context
        .get::<PublicEventMappingService>()
        .unwrap()
        .call(|service, _| service.0.clone())
        .unwrap();
    context
        .inject(
            "test.envelope-registration",
            InjectSpec::none(),
            move |plugin_context| {
                let registrar = registrar.clone();
                async move {
                    registrar.register(
                        &plugin_context,
                        vec![EventMapping::<EnvelopeEvent>::envelope(EventDelivery::Instance)
                            .into()],
                    )?;
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .unwrap()
        .ready()
        .await
        .unwrap();
    let workspace = workspace("mapping");
    let _session = scopes
        .0
        .bind_session("bound", &workspace, 1, SessionVisibility::Public)
        .unwrap();
    context
        .parallel::<EnvelopeEvent>(envelope(ENVELOPE_TYPE, UUID, Some("bound"), None))
        .await
        .unwrap();
    let records = journal
        .read(&EventView::workspace(workspace), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.event_type, ENVELOPE_TYPE);
    assert_eq!(records[0].event.payload, json!({"value": 42}));
    assert_eq!(records[0].event.session_id.as_deref(), Some("bound"));
    let saved = records[0]
        .envelope
        .as_ref()
        .expect("journal stores the envelope");
    assert_eq!(saved.uuid, UUID);
    assert_eq!(saved.session_id.as_deref(), Some("bound"));
    // 同一编号重发：按发布键去重，账本不重复落盘。
    context
        .parallel::<EnvelopeEvent>(envelope(ENVELOPE_TYPE, UUID, Some("bound"), None))
        .await
        .unwrap();
    assert_eq!(journal.position(), 1);
}

/// 会话未绑定：静默丢弃（D1），发布返回成功且不落盘。
#[tokio::test]
async fn unbound_session_is_dropped_silently() {
    let (_runtime, journal, scopes, _bus) = mount().await;
    let _session = scopes
        .0
        .bind_session("bound", &workspace("unbound"), 1, SessionVisibility::Public)
        .unwrap();
    let publisher = Publisher::new(scopes.0.clone()).unwrap();
    publisher
        .publish_envelope(
            envelope(ENVELOPE_TYPE, UUID, Some("unbound"), None),
            EventDelivery::Instance,
        )
        .await
        .unwrap();
    assert_eq!(journal.position(), 0);
}

/// 伪造信封（编号版本位不是 4/7）：发布失败，不落盘。
#[tokio::test]
async fn invalid_envelope_is_rejected() {
    let (_runtime, journal, scopes, _bus) = mount().await;
    let _session = scopes
        .0
        .bind_session("bound", &workspace("invalid"), 1, SessionVisibility::Public)
        .unwrap();
    let publisher = Publisher::new(scopes.0.clone()).unwrap();
    let result = publisher
        .publish_envelope(
            envelope(GLOBAL_TYPE, INVALID_UUID, Some("bound"), None),
            EventDelivery::Instance,
        )
        .await;
    assert!(result.is_err());
    assert_eq!(journal.position(), 0);
}

/// 进程级信封（全局发）：全局流一条记录，每个工作区视图也各见一条（目标 8）。
#[tokio::test]
async fn process_envelope_reaches_global_stream() {
    let (_runtime, journal, scopes, _bus) = mount().await;
    let process_workspace = workspace("process");
    let _session = scopes
        .0
        .bind_session("bound", &process_workspace, 1, SessionVisibility::Public)
        .unwrap();
    let publisher = Publisher::new(scopes.0.clone()).unwrap();
    publisher
        .publish_envelope(envelope(GLOBAL_TYPE, UUID, None, None), EventDelivery::Global)
        .await
        .unwrap();
    let global = journal
        .read(&EventView::global(None), 0, 64)
        .unwrap()
        .records;
    assert_eq!(global.len(), 1);
    assert_eq!(global[0].event.event_type, GLOBAL_TYPE);
    let workspace_records = journal
        .read(&EventView::workspace(process_workspace), 0, 64)
        .unwrap()
        .records;
    assert_eq!(workspace_records.len(), 1);
    assert_eq!(workspace_records[0].event.event_type, GLOBAL_TYPE);
}

/// 工作区级信封：一条工作区记录；没有任何会话的工作区静默丢弃。
#[tokio::test]
async fn workspace_envelope_writes_one_workspace_record() {
    let (_runtime, journal, scopes, _bus) = mount().await;
    let scoped = workspace("scoped");
    let _session = scopes
        .0
        .bind_session("bound", &scoped, 1, SessionVisibility::Public)
        .unwrap();
    let publisher = Publisher::new(scopes.0.clone()).unwrap();
    publisher
        .publish_envelope(
            envelope(GLOBAL_TYPE, UUID, None, Some(&scoped)),
            EventDelivery::Instance,
        )
        .await
        .unwrap();
    let records = journal
        .read(&EventView::workspace(scoped), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.session_id, None);
    assert!(records[0].envelope.is_some());
    // 没有会话的工作区：工作区流客户端与会话无关，同样落一条工作区记录。
    let empty = workspace("empty");
    publisher
        .publish_envelope(
            envelope(GLOBAL_TYPE, UUID, None, Some(&empty)),
            EventDelivery::Instance,
        )
        .await
        .unwrap();
    assert_eq!(journal.position(), 2);
    let empty_records = journal
        .read(&EventView::workspace(empty), 0, 64)
        .unwrap()
        .records;
    assert_eq!(empty_records.len(), 1);
}

/// 发布键按接收者区分且跨代次幂等：会话换代重绑后重发同一编号仍去重；
/// 同一编号发给另一个接收者则各落一条（键形如 `{编号}:{接收者}`）。
#[tokio::test]
async fn publication_key_dedups_across_generations_and_separates_receivers() {
    let (_runtime, journal, scopes, bus) = mount().await;
    bus.register_catalog(ENVELOPE_TYPE, EventVisibility::Workspace)
        .unwrap();
    let generation_workspace = workspace("generation");
    let _first = scopes
        .0
        .bind_session("s1", &generation_workspace, 1, SessionVisibility::Public)
        .unwrap();
    let publisher = Publisher::new(scopes.0.clone()).unwrap();
    publisher
        .publish_envelope(
            envelope(ENVELOPE_TYPE, UUID, Some("s1"), None),
            EventDelivery::Instance,
        )
        .await
        .unwrap();
    assert_eq!(journal.position(), 1);
    // 会话换代重绑（代次 2）：同一编号重发仍命中同一发布键，不重复落盘。
    let _rebound = scopes
        .0
        .bind_session("s1", &generation_workspace, 2, SessionVisibility::Public)
        .unwrap();
    publisher
        .publish_envelope(
            envelope(ENVELOPE_TYPE, UUID, Some("s1"), None),
            EventDelivery::Instance,
        )
        .await
        .unwrap();
    assert_eq!(
        journal.position(),
        1,
        "republishing the same uuid after a generation bump dedups by publication key"
    );
    // 同一编号发给另一个接收者：键里的接收者不同，各落一条。
    let _second = scopes
        .0
        .bind_session("s2", &generation_workspace, 1, SessionVisibility::Public)
        .unwrap();
    publisher
        .publish_envelope(
            envelope(ENVELOPE_TYPE, UUID, Some("s2"), None),
            EventDelivery::Instance,
        )
        .await
        .unwrap();
    assert_eq!(journal.position(), 2);
}

/// 拆旧轨后总线不再自挂监听：typed 事件没人登记映射就谁也不落账；
/// 注册器形态的发布器仍是唯一落账路径。
#[tokio::test]
async fn bus_no_longer_self_listens_typed_events() {
    use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
    use agent_runtime_contracts::services::execution_and_scheduling::events::EventEnvelope as RuntimeEnvelope;
    use agent_runtime_contracts::execution_and_scheduling::RunId;
    use core_contracts::{SessionId, TurnId};

    let (runtime, journal, scopes, bus) = mount().await;
    let context = runtime.context();
    let dual_workspace = workspace("dual");
    let _session = scopes
        .0
        .bind_session("bound", &dual_workspace, 1, SessionVisibility::Public)
        .unwrap();
    bus.register_catalog(ev::LlmChunkReceivedEvent::NAME, EventVisibility::Workspace)
        .unwrap();
    let properties = ev::LlmChunkReceived {
        session_id: SessionId::from("bound"),
        run_id: RunId::from("r"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        part_id: "prt_0".into(),
        field: ev::LlmChunkField::Text,
        chunk: "你".into(),
        display_delta: None,
    };
    // 没有登记映射的 typed 事件：总线不自挂监听，不落账。
    let typed = RuntimeEnvelope::new(UUID, ev::LlmChunkReceivedEvent::NAME, TIMESTAMP, properties.clone())
        .with_session_id("bound")
        .with_visibility(ev::EventVisibility::Public);
    context
        .parallel::<ev::LlmChunkReceivedEvent>(typed)
        .await
        .unwrap();
    assert_eq!(journal.position(), 0);
    // 注册器形态的发布器仍是唯一落账路径。
    let publisher = Publisher::new(scopes.0.clone()).unwrap();
    publisher
        .publish_envelope(
            PublicEventEnvelope::new(
                UUID,
                ev::LlmChunkReceivedEvent::NAME,
                TIMESTAMP,
                serde_json::to_value(&properties).unwrap(),
            )
            .with_visibility(EnvelopeVisibility::Public)
            .with_session_id("bound"),
            EventDelivery::Instance,
        )
        .await
        .unwrap();
    assert_eq!(journal.position(), 1);
}

/// 逐 token 热路径吞吐守护：完整链路（映射 → 发布器 → 绑定 → 桥接 → 账本）串行发布
/// 两千条分片，带进度重建，全部落账且不超宽裕时限。M7 拆旧轨前后都要绿。
#[tokio::test]
async fn chunk_envelope_throughput_stays_within_budget() {
    use agent_runtime_contracts::execution_and_scheduling::RunId;
    use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
    use agent_runtime_contracts::services::execution_and_scheduling::events::EventEnvelope as RuntimeEnvelope;
    use core_contracts::{SessionId, TurnId};
    use cordis_plugin_sdk::Event as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    let (runtime, journal, scopes, bus) = mount().await;
    let context = runtime.context();
    let registrar = context
        .get::<PublicEventMappingService>()
        .unwrap()
        .call(|service, _| service.0.clone())
        .unwrap();
    context
        .inject(
            "test.envelope-throughput",
            InjectSpec::none(),
            move |plugin_context| {
                let registrar = registrar.clone();
                async move {
                    registrar.register(
                        &plugin_context,
                        vec![EventMapping::<ev::LlmChunkReceivedEvent>::envelope_typed(
                            EventDelivery::Instance,
                        )
                        .into()],
                    )?;
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .unwrap()
        .ready()
        .await
        .unwrap();
    let throughput_workspace = workspace("throughput");
    let _session = scopes
        .0
        .bind_session("bound", &throughput_workspace, 1, SessionVisibility::Public)
        .unwrap();
    // 生产形态：预览处理器在位，逐条触发进度重建。
    let counter = Arc::new(AtomicUsize::new(0));
    let seen = counter.clone();
    assert!(bus.bind_progress(move |_| {
        seen.fetch_add(1, Ordering::Relaxed);
    }));
    let total = 2000;
    let started = Instant::now();
    for index in 0..total {
        let chunk = ev::LlmChunkReceived {
            session_id: SessionId::from("bound"),
            run_id: RunId::from("r"),
            turn_id: TurnId::from("t"),
            message_id: "msg-1".into(),
            part_id: "prt_0".into(),
            field: ev::LlmChunkField::Text,
            chunk: "你".into(),
            display_delta: None,
        };
        let envelope = RuntimeEnvelope::new(
            format!("0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c{:04x}", index),
            ev::LlmChunkReceivedEvent::NAME,
            "2026-12-17T00:00:00.005Z",
            chunk,
        )
        .with_session_id("bound")
        .with_visibility(ev::EventVisibility::Public);
        context
            .parallel::<ev::LlmChunkReceivedEvent>(envelope)
            .await
            .unwrap();
    }
    let elapsed = started.elapsed();
    assert_eq!(
        counter.load(Ordering::Relaxed),
        total,
        "progress reconstruction ran for every chunk"
    );
    assert_eq!(journal.position(), total as u64);
    // 宽裕时限：拦数量级回退，不做毫秒级断言。
    assert!(
        elapsed.as_secs() < 30,
        "published {total} chunks in {elapsed:?}"
    );
}

/// 静默会话（不落盘）的信封不进入公开日志：发布器在写入之前丢弃。
#[tokio::test]
async fn silent_session_envelope_is_not_journaled() {
    let (_runtime, journal, scopes, _bus) = mount().await;
    let silent_workspace = workspace("silent-session");
    let _session = scopes
        .0
        .bind_session("silent-child", &silent_workspace, 1, SessionVisibility::Silent)
        .unwrap();
    let publisher = Publisher::new(scopes.0.clone()).unwrap();
    publisher
        .publish_envelope(
            envelope(ENVELOPE_TYPE, UUID, Some("silent-child"), None),
            EventDelivery::Instance,
        )
        .await
        .unwrap();
    assert_eq!(journal.position(), 0, "a silent session writes nothing");
    assert!(
        journal
            .read(&EventView::workspace(silent_workspace), 0, 64)
            .unwrap()
            .records
            .is_empty(),
        "the silent session never appears in its workspace view"
    );
}
