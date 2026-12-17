//! `session.goal.updated` 注册器映射的信封发布与声明。

use super::*;
use core_contracts::sse_event::EventAppendError;
use core_runtime_services::public_events::{
    EventVisibility, Notification, PublicEventPublisher,
};
use cordis_plugin_sdk::{InjectSpec, Runtime};
use goal_contracts::{
    EventEnvelope, EventSessionGoalUpdatedProperties, EventVisibility as EnvelopeVisibility,
};
use serde_json::json;
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

type Recorded = Vec<(EventEnvelope<serde_json::Value>, EventDelivery)>;

/// 记录信封发布口的发布器；注册器映射不得再走旧的通知发布口。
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

/// 登记插件自己的映射组，返回运行时与发布记录。
async fn mounted() -> (Runtime, Arc<Mutex<Recorded>>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let publisher: Arc<dyn PublicEventPublisher> = Arc::new(RecordingPublisher(recorded.clone()));
    runtime
        .context()
        .inject(
            "test.goal-mappings",
            InjectSpec::none(),
            move |context| {
                let publisher = publisher.clone();
                async move {
                    for mapping in mappings() {
                        mapping.subscribe(&context, &publisher)?;
                    }
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .expect("the mapping registration plugin activates")
        .ready()
        .await
        .expect("the mapping registration plugin is ready");
    (runtime, recorded)
}

fn envelope(
    uuid: &str,
    visibility: EnvelopeVisibility,
) -> EventEnvelope<EventSessionGoalUpdatedProperties> {
    EventEnvelope::new(
        uuid,
        "session.goal.updated",
        "2026-12-17T00:00:00.000Z",
        EventSessionGoalUpdatedProperties {
            session_id: "s".into(),
            goal: None,
        },
    )
    .with_visibility(visibility)
    .with_session_id("s")
}

/// 公开信封经注册器映射原样交给信封发布口，并带上登记的实例级发送范围。
#[tokio::test]
async fn goal_envelope_publishes_with_the_declared_instance_delivery() {
    let (runtime, recorded) = mounted().await;
    runtime
        .context()
        .parallel::<SessionGoalUpdatedEvent>(envelope(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
            EnvelopeVisibility::Public,
        ))
        .await
        .expect("the event is dispatched");
    let recorded = recorded.lock().unwrap_or_else(|error| error.into_inner());
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].1, EventDelivery::Instance);
    assert_eq!(recorded[0].0.r#type, "session.goal.updated");
    assert_eq!(recorded[0].0.properties, json!({"sessionID": "s", "goal": null}));
    assert_eq!(recorded[0].0.session_id.as_deref(), Some("s"));
    assert_eq!(recorded[0].0.uuid, "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21");
}

/// 对内可见的信封不产生公开发布：静默跳过，不报错。
#[tokio::test]
async fn internal_goal_envelopes_are_skipped() {
    let (runtime, recorded) = mounted().await;
    runtime
        .context()
        .parallel::<SessionGoalUpdatedEvent>(envelope(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
            EnvelopeVisibility::Internal,
        ))
        .await
        .expect("the event is dispatched");
    let recorded = recorded.lock().unwrap_or_else(|error| error.into_inner());
    assert!(recorded.is_empty());
}

/// 映射把对外事件名声明为唯一输出，并按实例级发送推导工作区可见性。
#[test]
fn goal_mapping_declares_the_external_name_and_workspace_visibility() {
    let mapping: ErasedMapping =
        EventMapping::<SessionGoalUpdatedEvent>::envelope_typed(EventDelivery::Instance).into();
    assert_eq!(mapping.outputs(), &["session.goal.updated"]);
    assert_eq!(mapping.visibility(), EventVisibility::Workspace);
}
