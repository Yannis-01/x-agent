//! 问答事件由本插件登记后，经事件总线发布与迁移前形状一致的公开事件。

use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_sdk_integration::plugin::public_events::{
    PublicEventAdapterConfig, PublicEventAdaptersPlugin,
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use codeagent_plugin_tool_ask_user::{
    AskUserQuestionConfig, AskUserQuestionToolPlugin, QuestionAsked, QuestionAskedProperties,
    QuestionEvent, QuestionInfo, QuestionOptionInfo, QuestionRejected, QuestionRejectedProperties,
    QuestionReplied, QuestionRepliedProperties,
};
use cordis_plugin_sdk::Runtime;
use core_runtime_services::event_scopes::{EventScopesService, normalize_workspace};
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn registers_question_mappings_and_publishes_public_events() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let scopes_plugin = context.plugin(EventScopesPlugin, ()).await.unwrap();
    scopes_plugin.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let bus_plugin = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: PublicEventCatalog::default(),
                options: EventBusOptions::default(),
                scopes: Some(Arc::new(scopes.clone())),
                output: None,
            },
        )
        .await
        .unwrap();
    bus_plugin.ready().await.unwrap();
    let adapter = context
        .plugin(
            PublicEventAdaptersPlugin,
            PublicEventAdapterConfig::default(),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let question = context
        .plugin(
            AskUserQuestionToolPlugin,
            AskUserQuestionConfig {
                origin: codeagent_plugin_tool_ask_user::QuestionOrigin {
                    directory: std::env::temp_dir()
                        .join("question-public-events")
                        .to_string_lossy()
                        .into_owned(),
                    owner_id: "local-user".into(),
                },
                ..AskUserQuestionConfig::default()
            },
        )
        .await
        .unwrap();
    question.ready().await.unwrap();

    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("question-public-events-workspace")
            .to_string_lossy(),
    )
    .unwrap();
    let _session = scopes.0.bind_session("session", &workspace, 1).unwrap();
    let bus = context
        .get::<SseEventBusService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let mut events = bus.subscribe();

    let asked = QuestionAskedProperties {
        timestamp: 1,
        id: "q-1".into(),
        session_id: "session".into(),
        questions: vec![QuestionInfo {
            question: "Which?".into(),
            header: "Choice".into(),
            options: vec![QuestionOptionInfo {
                label: "A".into(),
                description: "First".into(),
                preview: None,
            }],
            multi_select: None,
        }],
        tool: None,
        agent_id: None,
        agent_name: None,
        agent_color: None,
    };
    context
        .emit::<QuestionAsked>(QuestionAsked::envelope(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e01".into(),
            "2026-12-08T02:08:00.401Z".into(),
            "session",
            asked.clone(),
        ))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.event_type, "question.asked");
    assert_eq!(event.session_id.as_deref(), Some("session"));
    assert_eq!(event.parent_session_id, None);
    assert_eq!(event.payload, serde_json::to_value(&asked).unwrap());

    let replied = QuestionRepliedProperties {
        timestamp: 2,
        session_id: "session".into(),
        request_id: "q-1".into(),
        answers: vec![vec!["A".into()]],
    };
    context
        .emit::<QuestionReplied>(QuestionReplied::envelope(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e02".into(),
            "2026-12-08T02:08:00.402Z".into(),
            "session",
            replied.clone(),
        ))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.event_type, "question.replied");
    assert_eq!(event.session_id.as_deref(), Some("session"));
    assert_eq!(event.parent_session_id, None);
    assert_eq!(event.payload, serde_json::to_value(&replied).unwrap());

    let rejected = QuestionRejectedProperties {
        timestamp: 3,
        session_id: "session".into(),
        request_id: "q-1".into(),
        reason: Some("declined".into()),
    };
    context
        .emit::<QuestionRejected>(QuestionRejected::envelope(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e03".into(),
            "2026-12-08T02:08:00.403Z".into(),
            "session",
            rejected.clone(),
        ))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.event_type, "question.rejected");
    assert_eq!(event.session_id.as_deref(), Some("session"));
    assert_eq!(event.parent_session_id, None);
    assert_eq!(event.payload, serde_json::to_value(&rejected).unwrap());
}
