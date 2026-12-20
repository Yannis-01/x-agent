//! 注册器形态信封映射的单元测试；由 `src/public_events.rs` 经 `#[path]` 挂入。

use super::*;
use cordis_rs::{DispatchError, InjectSpec};
use core_domain_events::{EventEnvelope, EventVisibility as EnvelopeVisibility};
use serde_json::json;
use std::error::Error as _;
use std::sync::{Arc, Mutex};

/// 测试事件：Args 就是统一信封。
struct EnvelopeEvent;

impl Event for EnvelopeEvent {
    const NAME: &'static str = "test.envelope.event";
    type Args = EventEnvelope<serde_json::Value>;
    type Output = ();
}

/// 测试事件：Args 是 typed 信封，载荷由映射擦除为 JSON。
struct TypedEvent;

impl Event for TypedEvent {
    const NAME: &'static str = "test.typed.envelope";
    type Args = EventEnvelope<TypedProps>;
    type Output = ();
}

/// typed 信封的业务载荷。
#[derive(Clone, serde::Serialize)]
struct TypedProps {
    text: String,
}

/// 恒定无法序列化的业务载荷：映射按不可发布处理。
#[derive(Clone)]
struct Unserializable;

impl serde::Serialize for Unserializable {
    fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("payload cannot be serialized"))
    }
}

/// 载荷无法序列化的 typed 信封事件。
struct UnserializableEvent;

impl Event for UnserializableEvent {
    const NAME: &'static str = "test.unserializable.envelope";
    type Args = EventEnvelope<Unserializable>;
    type Output = ();
}

type Recorded = Vec<(EventEnvelope<serde_json::Value>, EventDelivery)>;

/// 记录信封发布口调用的发布器；信封发布口是唯一的发布路径。
struct RecordingPublisher(Arc<Mutex<Recorded>>);

impl PublicEventPublisher for RecordingPublisher {
    fn publish_envelope<'a>(
        &'a self,
        envelope: EventEnvelope<serde_json::Value>,
        delivery: EventDelivery,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((envelope, delivery));
        Box::pin(std::future::ready(Ok(())))
    }
}

/// 发布口恒定失败的发布器：用于验证发布失败映射为回调错误。
struct FailingPublisher;

impl PublicEventPublisher for FailingPublisher {
    fn publish_envelope<'a>(
        &'a self,
        _envelope: EventEnvelope<serde_json::Value>,
        _delivery: EventDelivery,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        Box::pin(std::future::ready(Err(EventAppendError::Busy)))
    }
}

/// 把一条映射挂到运行时并接到给定发布器。
async fn mounted_with(
    mapping: ErasedMapping,
    publisher: Arc<dyn PublicEventPublisher>,
) -> cordis_rs::Runtime {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let mapping = Arc::new(mapping);
    runtime
        .context()
        .inject(
            "test.declarative-mapping",
            InjectSpec::none(),
            move |context| {
                let publisher = publisher.clone();
                let mapping = mapping.clone();
                async move {
                    mapping.subscribe(&context, &publisher)?;
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .unwrap()
        .ready()
        .await
        .unwrap();
    runtime
}

/// 按给定发送范围登记一条统一信封映射，返回运行时与发布记录。
async fn mounted(delivery: EventDelivery) -> (cordis_rs::Runtime, Arc<Mutex<Recorded>>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let publisher: Arc<dyn PublicEventPublisher> = Arc::new(RecordingPublisher(recorded.clone()));
    let runtime = mounted_with(
        EventMapping::<EnvelopeEvent>::envelope(delivery).into(),
        publisher,
    )
    .await;
    (runtime, recorded)
}

fn public_envelope(session: &str) -> EventEnvelope<serde_json::Value> {
    EventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        EnvelopeEvent::NAME,
        "2026-12-17T00:00:00.000Z",
        json!({"value": 42}),
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id(session)
}

/// 登记即声明：公开信封经注册器形态原样交给信封发布口，并带上登记的发送范围。
#[tokio::test]
async fn declarative_mapping_publishes_public_envelopes_with_declared_delivery() {
    let (runtime, recorded) = mounted(EventDelivery::Instance).await;
    runtime
        .context()
        .parallel::<EnvelopeEvent>(public_envelope("session-1"))
        .await
        .unwrap();
    let recorded = recorded.lock().unwrap_or_else(|error| error.into_inner());
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].1, EventDelivery::Instance);
    assert_eq!(recorded[0].0.r#type, "test.envelope.event");
    assert_eq!(recorded[0].0.properties, json!({"value": 42}));
    assert_eq!(recorded[0].0.session_id.as_deref(), Some("session-1"));
}

/// 对内可见的信封不产生公开发布：静默跳过，不报错。
#[tokio::test]
async fn declarative_mapping_skips_envelopes_that_are_not_public() {
    let (runtime, recorded) = mounted(EventDelivery::Global).await;
    let internal = EventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e22",
        EnvelopeEvent::NAME,
        "2026-12-17T00:00:00.001Z",
        json!({"value": 43}),
    );
    runtime
        .context()
        .parallel::<EnvelopeEvent>(internal)
        .await
        .unwrap();
    let recorded = recorded.lock().unwrap_or_else(|error| error.into_inner());
    assert!(recorded.is_empty());
}

/// 登记即声明：两个形态都把事件名声明为唯一输出口，并按发送范围折算可见性。
#[test]
fn mappings_declare_outputs_and_visibility() {
    let instance: ErasedMapping =
        EventMapping::<EnvelopeEvent>::envelope(EventDelivery::Instance).into();
    assert_eq!(instance.outputs(), &["test.envelope.event"]);
    assert_eq!(instance.visibility(), EventVisibility::Workspace);
    let global: ErasedMapping = EventMapping::<EnvelopeEvent>::envelope(EventDelivery::Global)
        .into();
    assert_eq!(global.outputs(), &["test.envelope.event"]);
    assert_eq!(global.visibility(), EventVisibility::WorkspaceOrProcess);
    let typed: ErasedMapping = EventMapping::<TypedEvent>::envelope_typed(EventDelivery::Instance)
        .into();
    assert_eq!(typed.outputs(), &["test.typed.envelope"]);
    assert_eq!(typed.visibility(), EventVisibility::Workspace);
    let typed_global: ErasedMapping =
        EventMapping::<TypedEvent>::envelope_typed(EventDelivery::Global).into();
    assert_eq!(typed_global.outputs(), &["test.typed.envelope"]);
    assert_eq!(typed_global.visibility(), EventVisibility::WorkspaceOrProcess);
}

/// typed 信封事件：注册器形态在映射内把载荷擦除为 JSON，外层逐项透传。
#[tokio::test]
async fn typed_envelope_mapping_erases_properties_and_passes_outer_through() {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let publisher: Arc<dyn PublicEventPublisher> = Arc::new(RecordingPublisher(recorded.clone()));
    let runtime = mounted_with(
        EventMapping::<TypedEvent>::envelope_typed(EventDelivery::Instance).into(),
        publisher,
    )
    .await;
    let mut tags = std::collections::BTreeMap::new();
    tags.insert("span".to_owned(), "turn-7".to_owned());
    let typed = EventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e23",
        TypedEvent::NAME,
        "2026-12-17T00:00:00.002Z",
        TypedProps {
            text: "你好".into(),
        },
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_source("test-plugin")
    .with_session_id("s1")
    .with_workspace("/tmp/workspace-a")
    .with_tags(tags);
    runtime
        .context()
        .parallel::<TypedEvent>(typed)
        .await
        .unwrap();
    let recorded = recorded.lock().unwrap_or_else(|error| error.into_inner());
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].1, EventDelivery::Instance);
    let erased = &recorded[0].0;
    assert_eq!(erased.uuid, "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e23");
    assert_eq!(erased.r#type, "test.typed.envelope");
    assert_eq!(erased.properties, json!({"text": "你好"}));
    assert_eq!(erased.visibility, EnvelopeVisibility::Public);
    assert_eq!(erased.timestamp, "2026-12-17T00:00:00.002Z");
    assert_eq!(erased.source.as_deref(), Some("test-plugin"));
    assert_eq!(erased.session_id.as_deref(), Some("s1"));
    assert_eq!(erased.workspace.as_deref(), Some("/tmp/workspace-a"));
    assert_eq!(
        erased
            .meta
            .tags
            .as_ref()
            .and_then(|tags| tags.get("span"))
            .map(String::as_str),
        Some("turn-7")
    );
    assert_eq!(erased.version, "v1");
}

/// typed 信封的非公开信封同样静默跳过：不发布也不报错。
#[tokio::test]
async fn typed_mapping_skips_envelopes_that_are_not_public() {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let publisher: Arc<dyn PublicEventPublisher> = Arc::new(RecordingPublisher(recorded.clone()));
    let runtime = mounted_with(
        EventMapping::<TypedEvent>::envelope_typed(EventDelivery::Instance).into(),
        publisher,
    )
    .await;
    let internal = EventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e24",
        TypedEvent::NAME,
        "2026-12-17T00:00:00.003Z",
        TypedProps {
            text: "internal".into(),
        },
    )
    .with_session_id("s1");
    runtime
        .context()
        .parallel::<TypedEvent>(internal)
        .await
        .unwrap();
    let recorded = recorded.lock().unwrap_or_else(|error| error.into_inner());
    assert!(recorded.is_empty());
}

/// 载荷擦除失败（无法序列化）：按不可发布处理，静默跳过，派发不报错。
#[tokio::test]
async fn typed_payload_that_cannot_be_serialized_is_skipped() {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let publisher: Arc<dyn PublicEventPublisher> = Arc::new(RecordingPublisher(recorded.clone()));
    let runtime = mounted_with(
        EventMapping::<UnserializableEvent>::envelope_typed(EventDelivery::Instance).into(),
        publisher,
    )
    .await;
    let payload = EventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e25",
        UnserializableEvent::NAME,
        "2026-12-17T00:00:00.004Z",
        Unserializable,
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s1");
    runtime
        .context()
        .parallel::<UnserializableEvent>(payload)
        .await
        .unwrap();
    let recorded = recorded.lock().unwrap_or_else(|error| error.into_inner());
    assert!(recorded.is_empty());
}

/// 发布失败映射为回调错误：信封发布口的失败随事件派发上报，原始失败保留在错误链里。
#[tokio::test]
async fn envelope_publish_failure_maps_to_callback_error() {
    let runtime = mounted_with(
        EventMapping::<EnvelopeEvent>::envelope(EventDelivery::Instance).into(),
        Arc::new(FailingPublisher),
    )
    .await;
    let result = runtime
        .context()
        .parallel::<EnvelopeEvent>(public_envelope("session-1"))
        .await;
    let Err(DispatchError::Callbacks(failures)) = result else {
        panic!("publish failures must surface as callback failures");
    };
    assert_eq!(failures.len(), 1);
    let source = failures[0]
        .error
        .source()
        .expect("the callback error carries the append failure");
    assert!(
        source.downcast_ref::<EventAppendError>().is_some(),
        "the failure source is the publisher's append error"
    );
}

/// typed 形态的发布失败同样映射为回调错误。
#[tokio::test]
async fn typed_publish_failure_maps_to_callback_error() {
    let runtime = mounted_with(
        EventMapping::<TypedEvent>::envelope_typed(EventDelivery::Instance).into(),
        Arc::new(FailingPublisher),
    )
    .await;
    let typed = EventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e26",
        TypedEvent::NAME,
        "2026-12-17T00:00:00.005Z",
        TypedProps {
            text: "fail".into(),
        },
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s1");
    let result = runtime.context().parallel::<TypedEvent>(typed).await;
    assert!(matches!(result, Err(DispatchError::Callbacks(_))));
}
