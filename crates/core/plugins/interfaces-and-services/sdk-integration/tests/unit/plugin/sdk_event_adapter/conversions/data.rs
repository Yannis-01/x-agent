use super::*;
use crate::plugin::sdk_event_adapter::conversions::EVENT_ADAPTERS;

#[test]
fn renamed_event_uses_the_sdk_type_in_the_sse_name_and_payload() {
    let event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "permission-approval/request.timed_out",
        "2026-12-08T02:08:00.407Z",
        json!({"requestID": "r", "reason": "deadline"}),
    )
    .with_visibility(EnvelopeVisibility::Public);
    let adapter = EVENT_ADAPTERS.get(event.r#type.as_str()).copied();
    for global in [false, true] {
        let frame = convert(&event, "journal:1", None, global, adapter).unwrap();
        assert_eq!(frame.event, "permission.timeout");
        let payload = if global {
            &frame.data["payload"]
        } else {
            &frame.data
        };
        assert_eq!(
            payload,
            &json!({"id": "journal:1", "type": "permission.timeout",
                                   "properties": {"requestId": "r", "reason": "deadline"}})
        );
    }
}

#[test]
fn catalog_properties_supply_the_sdk_discriminator() {
    use crate::plugin::sdk_event_adapter::adapted::AdaptedEvent;
    use core_wire::events::catalog::EventCatalogModelUpdatedProperties;

    let event = AdaptedEvent::new(EventCatalogModelUpdatedProperties {
        revision: Some(3.0),
        model: None,
    })
    .unwrap();

    assert_eq!(
        event.into_parts(),
        ("catalog.model.updated".to_owned(), json!({"revision": 3.0}))
    );
}

#[test]
fn process_level_events_pass_through_without_session_or_workspace_keys() {
    // `global.config.updated` has no translation entry: the envelope record reads
    // back with its own name and the payload as properties. Being a process-level
    // fact the envelope carries neither a session nor a workspace, so neither key
    // is injected on any view.
    let event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "global.config.updated",
        "2026-12-17T00:00:00.000Z",
        json!({"info": {"verbose": true}, "patch": {"verbose": true}}),
    )
    .with_visibility(EnvelopeVisibility::Public);
    let expected = json!({
        "id": "journal:2",
        "type": "global.config.updated",
        "properties": {"info": {"verbose": true}, "patch": {"verbose": true}}
    });
    for global in [false, true] {
        let frame = convert(&event, "journal:2", None, global, None).unwrap();
        assert_eq!(frame.event, "global.config.updated");
        if global {
            assert_eq!(frame.data["directory"], json!(null));
            assert_eq!(frame.data["payload"], expected);
        } else {
            assert_eq!(frame.data, expected);
        }
    }
}
