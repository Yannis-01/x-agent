//! `question.*` 的注册器声明与信封路由：载荷原样透传，路由由信封外层推导。

use super::*;
use crate::question::{EVENT_SOURCE, QuestionEvent};
use cordis_plugin_sdk::{Event, InjectSpec, Runtime};
use core_contracts::sse_event::EventAppendError;
use core_domain_events::{EventEnvelope, EventVisibility as EnvelopeVisibility};
use core_runtime_services::public_events::{
    EventDelivery, EventVisibility, Notification, PublicEventPublisher,
};
use core_wire::events::question::{
    EventQuestionAskedProperties, EventQuestionRejectedProperties, EventQuestionRepliedProperties,
    QuestionInfo, QuestionOption,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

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

/// 按注册器形态登记问答三事件，返回运行时与发布记录。
async fn mounted() -> (Runtime, Arc<Mutex<Recorded>>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let publisher: Arc<dyn PublicEventPublisher> = Arc::new(RecordingPublisher(recorded.clone()));
    let mappings = Arc::new(mappings());
    runtime
        .context()
        .inject(
            "test.question-declarative-mappings",
            InjectSpec::none(),
            move |context| {
                let publisher = publisher.clone();
                let mappings = mappings.clone();
                async move {
                    for mapping in mappings.iter() {
                        mapping.subscribe(&context, &publisher)?;
                    }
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

fn asked_properties() -> EventQuestionAskedProperties {
    EventQuestionAskedProperties {
        id: "q-1".into(),
        session_id: "s1".into(),
        questions: vec![QuestionInfo {
            question: "继续吗？".into(),
            header: "确认".into(),
            options: vec![QuestionOption {
                label: "继续".into(),
                description: "往下执行".into(),
                preview: None,
            }],
            multi_select: None,
        }],
        tool: None,
        agent_id: None,
        agent_name: None,
        agent_color: None,
    }
}

fn replied_properties() -> EventQuestionRepliedProperties {
    EventQuestionRepliedProperties {
        session_id: "s1".into(),
        request_id: "q-1".into(),
        answers: vec![vec!["继续".into()]],
    }
}

fn rejected_properties() -> EventQuestionRejectedProperties {
    EventQuestionRejectedProperties {
        session_id: "s1".into(),
        request_id: "q-1".into(),
        reason: Some("不需要".into()),
    }
}

/// 登记即声明：三条映射各以自己的事件名为唯一输出口，按实例级发送范围折算可见性。
#[test]
fn question_mappings_declare_contract_events_at_instance_level() {
    let mappings = mappings();
    assert_eq!(mappings.len(), 3);
    assert_eq!(mappings[0].outputs(), &["question.asked"]);
    assert_eq!(mappings[1].outputs(), &["question.replied"]);
    assert_eq!(mappings[2].outputs(), &["question.rejected"]);
    for mapping in &mappings {
        assert_eq!(mapping.visibility(), EventVisibility::Workspace);
    }
}

/// 注册器形态的问答映射把公开信封原样交给信封发布口：外层会话推导路由，
/// 载荷擦除为 JSON 透传，来源与可见范围由事件自身固定。
#[tokio::test]
async fn question_mappings_publish_public_envelopes_through_the_envelope_port() {
    let (runtime, recorded) = mounted().await;
    let context = runtime.context();
    let asked = asked_properties();
    context
        .parallel::<QuestionAsked>(QuestionAsked::envelope(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e31".into(),
            "2026-12-17T00:00:00.000Z".into(),
            "s1",
            asked.clone(),
        ))
        .await
        .unwrap();
    let replied = replied_properties();
    context
        .parallel::<QuestionReplied>(QuestionReplied::envelope(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e32".into(),
            "2026-12-17T00:00:00.001Z".into(),
            "s1",
            replied.clone(),
        ))
        .await
        .unwrap();
    let rejected = rejected_properties();
    context
        .parallel::<QuestionRejected>(QuestionRejected::envelope(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e33".into(),
            "2026-12-17T00:00:00.002Z".into(),
            "s1",
            rejected.clone(),
        ))
        .await
        .unwrap();
    let recorded = recorded.lock().unwrap_or_else(|error| error.into_inner());
    assert_eq!(recorded.len(), 3);
    for (_, delivery) in recorded.iter() {
        assert_eq!(*delivery, EventDelivery::Instance);
    }
    let asked_envelope = &recorded[0].0;
    assert_eq!(asked_envelope.uuid, "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e31");
    assert_eq!(asked_envelope.r#type, QuestionAsked::NAME);
    assert_eq!(asked_envelope.session_id.as_deref(), Some("s1"));
    assert_eq!(asked_envelope.visibility, EnvelopeVisibility::Public);
    assert_eq!(asked_envelope.source.as_deref(), Some(EVENT_SOURCE));
    assert_eq!(
        asked_envelope.properties,
        serde_json::to_value(&asked).unwrap()
    );
    let replied_envelope = &recorded[1].0;
    assert_eq!(replied_envelope.r#type, QuestionReplied::NAME);
    assert_eq!(
        replied_envelope.properties,
        serde_json::to_value(&replied).unwrap()
    );
    assert_eq!(
        replied_envelope.properties["sessionID"].as_str(),
        Some("s1"),
        "the contract payload keeps its own session field"
    );
    let rejected_envelope = &recorded[2].0;
    assert_eq!(rejected_envelope.r#type, QuestionRejected::NAME);
    assert_eq!(
        rejected_envelope.properties,
        serde_json::to_value(&rejected).unwrap()
    );
}
