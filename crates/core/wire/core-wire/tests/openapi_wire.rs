use core_wire::{events, requests, responses};
use serde_json::{from_value, json, to_value};

#[test]
fn prompt_status_parameters_and_response_use_the_openapi_wire_names() {
    let path: requests::prompt::SessionPromptStatusPath =
        from_value(json!({"sessionID": "session-1", "promptID": "prompt-1"})).unwrap();
    assert_eq!(path.session_id, "session-1");
    assert_eq!(path.prompt_id, "prompt-1");

    let query: requests::prompt::SessionPromptStatusQuery =
        from_value(json!({"workspace": "workspace-1"})).unwrap();
    assert_eq!(query.workspace.as_deref(), Some("workspace-1"));
    assert!(query.directory.is_none());

    let response: responses::prompt::SessionPromptStatusResponse200 =
        from_value(json!({"status": "running"})).unwrap();
    assert_eq!(
        response.status,
        responses::prompt::PromptStatusResponseStatus::Running
    );
    assert_eq!(to_value(response).unwrap(), json!({"status": "running"}));
}

#[test]
fn optional_nullable_fields_distinguish_null_from_missing() {
    use requests::session::SessionUpdateRequest;

    let missing = from_value::<SessionUpdateRequest>(json!({})).unwrap();
    let clear = from_value::<SessionUpdateRequest>(json!({"tag": null})).unwrap();
    assert_eq!(missing.tag, None);
    assert_eq!(clear.tag, Some(None));
    assert_eq!(to_value(missing).unwrap(), json!({}));
    assert_eq!(to_value(clear).unwrap(), json!({"tag": null}));
    assert!(from_value::<SessionUpdateRequest>(json!({"title": null})).is_err());
}

#[test]
fn shared_sse_event_decodes_by_its_wire_discriminator() {
    let wire = json!({
        "id": "event-1",
        "type": "session.idle",
        "properties": {"sessionID": "session-1", "runningSubagents": 0.0}
    });

    let event = from_value::<events::event::Event>(wire.clone()).unwrap();
    assert!(matches!(event, events::event::Event::EventSessionIdle(_)));
    assert_eq!(to_value(event).unwrap(), wire);
}

#[test]
fn changed_response_shapes_have_distinct_versioned_types() {
    use responses::mcp::{McpConnectResponse200V1, McpConnectResponse200V2};

    let v1 = json!(true);
    let v2 = json!({"name": "test", "status": "connected"});
    let legacy = from_value::<McpConnectResponse200V1>(v1.clone()).unwrap();
    let current = from_value::<McpConnectResponse200V2>(v2.clone()).unwrap();
    assert_eq!(to_value(legacy).unwrap(), v1);
    assert_eq!(to_value(current).unwrap(), v2);
    assert!(from_value::<McpConnectResponse200V1>(v2).is_err());
    assert!(from_value::<McpConnectResponse200V2>(v1).is_err());
}
