use super::*;
use crate::plugin::sdk_event_adapter::conversions::permission;

#[test]
fn renamed_event_uses_the_sdk_type_in_the_sse_name_and_payload() {
    let event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "example.approval_expired",
        "2026-12-08T02:08:00.407Z",
        json!({"requestID": "r", "reason": "deadline"}),
    )
    .with_visibility(EnvelopeVisibility::Public);
    for global in [false, true] {
        let frame = convert(&event, "journal:1", None, global, Some(permission::timeout)).unwrap();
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
