use codeagent_plugin_sdk_integration::plugin::sdk_event_adapter::PublicEventAdapterPlugin;
use cordis_plugin_sdk::Runtime;
use serde_json::json;

#[tokio::test]
async fn server_output_matches_sdk_event_properties() {
    use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
    use sdk_integration_contracts::services::sse_output::{SseOutputFrame, SseOutputService};
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let adapter = ctx
        .plugin(PublicEventAdapterPlugin, Default::default())
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let service = ctx.get::<SseOutputService>().unwrap();
    let mut envelope = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "permission.timeout",
        "2026-12-08T02:08:00.407Z",
        json!({"requestID": "r", "reason": "deadline", "extra": 9}),
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s")
    .with_workspace("C:/a");
    let original = envelope.clone();
    let frame = SseOutputFrame::Data {
        event: envelope.clone(),
        fact_id: "journal:1".into(),
        parent_session_id: Some("parent".into()),
        global: true,
    };
    let wire = service
        .call(|service, _| service.0.convert(&frame))
        .unwrap()
        .unwrap();
    assert_eq!(wire.event, "permission.timeout");
    assert_eq!(wire.data["directory"], "C:/a");
    assert!(wire.data.get("workspace").is_none());
    assert_eq!(wire.data["payload"]["id"], "journal:1");
    let decoded: core_wire::events::permission::EventPermissionTimeout =
        serde_json::from_value(wire.data["payload"].clone()).unwrap();
    assert_eq!(decoded.properties.request_id, "r");
    assert_eq!(decoded.properties.reason, "deadline");
    assert_eq!(envelope, original);
    envelope.properties = json!({"requestID": "r"});
    let invalid = service
        .call(|service, _| {
            service.0.convert(&SseOutputFrame::Data {
                event: envelope.clone(),
                fact_id: "journal:2".into(),
                parent_session_id: None,
                global: false,
            })
        })
        .unwrap();
    assert!(matches!(
        invalid,
        Err(sdk_integration_contracts::services::sse_output::SseOutputError::InvalidEnvelope)
    ));
    envelope.properties = original.properties;
    envelope.visibility = EnvelopeVisibility::Internal;
    assert!(
        service
            .call(|service, _| service.0.convert(&SseOutputFrame::Data {
                event: envelope,
                fact_id: "journal:2".into(),
                parent_session_id: None,
                global: false,
            }))
            .unwrap()
            .is_err()
    );
    let connected = service
        .call(|service, _| {
            service.0.convert(&SseOutputFrame::Connected {
                epoch: "epoch".into(),
                journal_id: "durable-journal".into(),
                workspace: None,
                global: true,
                cursor: "cursor".into(),
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(connected.event, "server.connected");
    let connected: core_wire::events::server::EventServerConnected = serde_json::from_value(
        json!({"id": "test", "type": connected.event, "properties": connected.data}),
    )
    .unwrap();
    assert_eq!(connected.properties["epoch"], "epoch");
    let heartbeat = service
        .call(|service, _| {
            service
                .0
                .convert(&SseOutputFrame::Heartbeat { interval_ms: 15000 })
        })
        .unwrap()
        .unwrap();
    assert_eq!(heartbeat.event, "server.heartbeat");
    let properties: core_wire::events::server::EventServerHeartbeatProperties =
        serde_json::from_value(heartbeat.data).unwrap();
    assert_eq!(properties.interval_ms, 15000.0);
    let reset = service
        .call(|service, _| {
            service.0.convert(&SseOutputFrame::Reset {
                reason: "event_history_expired".into(),
                cursor: "cursor".into(),
                current_event_id: "journal:9".into(),
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(reset.event, "server.stream_reset");
    assert_eq!(
        reset.data,
        json!({"reason": "event_history_expired", "current_event_id": "journal:9"})
    );
    assert!(
        service
            .call(|service, _| service.0.convert(&SseOutputFrame::Checkpoint {
                cursor: "cursor".into(),
                replay_complete: true,
            }))
            .unwrap()
            .is_err()
    );
    adapter.dispose().await.unwrap();
    assert!(
        service
            .call(|service, _| service.0.convert(&frame))
            .is_err()
    );
}
