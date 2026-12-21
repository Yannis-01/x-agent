use super::*;
use core_contracts::{ErrorCategory, ModelUsage, structured_model::CallFailure};
use model_access_contracts::events::{ModelCallResult, SessionModelResultReady};
use serde_json::json;

#[test]
fn only_public_deployment_catalog_events_can_be_broadcast() {
    use core_domain_events::EventVisibility::{Internal, Public};
    let event = EventEnvelope::new("id", providers::CatalogUpdatedEvent::NAME, "time", ())
        .with_visibility(providers::CatalogUpdatedEvent::VISIBILITY);
    assert!(public_deployment(&event));
    assert_eq!(providers::CatalogModelUpdatedEvent::VISIBILITY, Public);
    assert!(!public_deployment(&event.clone().with_visibility(Internal)));
    assert!(!public_deployment(
        &event.clone().with_workspace("workspace")
    ));
    assert!(!public_deployment(
        &event.clone().with_session_id("session")
    ));
    assert!(!public_deployment(
        &event.with_tags([("owner_id".into(), "private".into())].into())
    ));
}

fn result(outcome: ModelCallResult) -> SessionModelResultReady {
    SessionModelResultReady {
        model_id: "model".into(),
        model_request_id: "request".into(),
        result: outcome,
    }
}

#[test]
fn only_public_content_enters_the_event_journal() {
    let payload = result(ModelCallResult::Succeeded {
        message_id: Some("reply".into()),
        content: vec![
            ContentBlock::Text {
                text: "answer".into(),
                citations: None,
                cache_control: None,
            },
            ContentBlock::ToolUse {
                id: "tool-1".into(),
                name: "read".into(),
                input: json!({"file": "example"}),
                caller: None,
                cache_control: None,
            },
            ContentBlock::RedactedThinking {
                data: "do-not-publish".into(),
            },
        ],
        usage: ModelUsage {
            input_tokens: 10,
            output_tokens: 2,
            ..Default::default()
        },
        stop_reason: StopReason::ToolUse,
    });
    let projected = public_result(&payload);
    assert_eq!(projected["kind"], "reply");
    assert_eq!(
        projected["content"],
        json!([
            {"type":"text","text":"answer"},
            {"type":"tool_use","id":"tool-1","name":"read","input":{"file":"example"}}
        ])
    );
    assert_eq!(projected["stop_reason"], "tool_use");
    assert!(!projected.to_string().contains("do-not-publish"));
}

#[test]
fn upstream_error_body_stays_private() {
    let mut failure = CallFailure::from(ErrorCategory::Timeout);
    failure.raw_error = Some("private upstream response".into());
    let projected = public_result(&result(ModelCallResult::Failed(failure.to_public_error())));
    assert_eq!(projected["kind"], "failed");
    assert_eq!(projected["error_code"], "timeout");
    assert!(!projected.to_string().contains("private upstream response"));
}

#[tokio::test]
async fn sdk_message_is_opt_in_except_in_headless_mode() {
    assert!(!sdk_messages_enabled(false, None).await);
    assert!(sdk_messages_enabled(true, None).await);
}
