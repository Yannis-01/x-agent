//! 注册器形态信封映射的单元测试；由 `src/public_events.rs` 经 `#[path]` 挂入。

use super::*;
use cordis_rs::InjectSpec;
use core_domain_events::{EventEnvelope, EventVisibility as EnvelopeVisibility};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// 测试事件：Args 就是统一信封。
struct EnvelopeEvent;

impl Event for EnvelopeEvent {
    const NAME: &'static str = "test.envelope.event";
    type Args = EventEnvelope<serde_json::Value>;
    type Output = ();
}

type Recorded = Vec<(EventEnvelope<serde_json::Value>, EventDelivery)>;

/// 记录信封发布口的发布器；注册器形态不得再走旧的通知发布口。
struct RecordingPublisher(Arc<Mutex<Recorded>>);

impl PublicEventPublisher for RecordingPublisher {
    fn publish<'a>(
        &'a self,
        _notification: Notification,
        _visibility: EventVisibility,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        unreachable!("declarative mappings publish envelopes, not notifications")
    }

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

/// 按给定发送范围登记一条注册器形态的映射，返回运行时与发布记录。
async fn mounted(delivery: EventDelivery) -> (cordis_rs::Runtime, Arc<Mutex<Recorded>>) {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let publisher: Arc<dyn PublicEventPublisher> = Arc::new(RecordingPublisher(recorded.clone()));
    let mapping: Arc<ErasedMapping> =
        Arc::new(EventMapping::<EnvelopeEvent>::envelope(delivery).into());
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

/// 注册器形态把事件名声明为唯一输出口，并按发送范围推导可见性。
#[test]
fn envelope_mapping_declares_outputs_and_visibility() {
    let instance: ErasedMapping = EventMapping::<EnvelopeEvent>::envelope(EventDelivery::Instance)
        .into();
    assert_eq!(instance.outputs(), &["test.envelope.event"]);
    assert_eq!(instance.visibility(), EventVisibility::Workspace);
    let global: ErasedMapping = EventMapping::<EnvelopeEvent>::envelope(EventDelivery::Global)
        .into();
    assert_eq!(global.visibility(), EventVisibility::WorkspaceOrProcess);
}

/// typed 信封事件：注册器形态在映射内把载荷擦除为 JSON，外层原样透传。
#[tokio::test]
async fn typed_envelope_mapping_erases_properties_and_publishes() {
    #[derive(Clone, serde::Serialize)]
    struct TypedProps {
        text: String,
    }
    struct TypedEvent;
    impl Event for TypedEvent {
        const NAME: &'static str = "test.typed.envelope";
        type Args = EventEnvelope<TypedProps>;
        type Output = ();
    }
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let publisher: Arc<dyn PublicEventPublisher> = Arc::new(RecordingPublisher(recorded.clone()));
    let mapping: Arc<ErasedMapping> =
        Arc::new(EventMapping::<TypedEvent>::envelope_typed(EventDelivery::Instance).into());
    runtime
        .context()
        .inject(
            "test.typed-envelope-mapping",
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
    let typed = EventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e23",
        TypedEvent::NAME,
        "2026-12-17T00:00:00.002Z",
        TypedProps {
            text: "你好".into(),
        },
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s1");
    runtime
        .context()
        .parallel::<TypedEvent>(typed)
        .await
        .unwrap();
    let recorded = recorded.lock().unwrap_or_else(|error| error.into_inner());
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].1, EventDelivery::Instance);
    assert_eq!(recorded[0].0.r#type, "test.typed.envelope");
    assert_eq!(recorded[0].0.properties, json!({"text": "你好"}));
    assert_eq!(recorded[0].0.session_id.as_deref(), Some("s1"));
    assert_eq!(recorded[0].0.uuid, "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e23");
}
