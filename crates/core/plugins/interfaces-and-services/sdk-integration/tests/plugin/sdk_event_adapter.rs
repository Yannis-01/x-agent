use codeagent_plugin_sdk_integration::plugin::sdk_event_adapter::PublicEventAdapterPlugin;
use codeagent_plugin_sdk_integration::plugin::sdk_event_adapter::SdkEventAdapterPlugin;
use cordis_plugin_sdk::{FiberState, InjectSpec, Runtime};
use core_contracts::sse_event::ServerEvent;
use core_wire::events::event::Event;
use sdk_integration_contracts::services::sdk_event_conversion::SdkEventConversionService;
use serde_json::{Value, json};

fn event(kind: &str, payload: Value) -> ServerEvent {
    ServerEvent {
        id: "evt_7".into(),
        sequence: 7,
        event_type: kind.into(),
        payload,
        session_id: None,
        parent_session_id: None,
        created_at: "2026-12-03T00:00:00Z".into(),
    }
}

#[tokio::test]
async fn converter_reads_the_bus_envelope_and_validates_public_events() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    // 只有需要转换功能的装配路径才注册提供方；消费者只声明服务依赖。
    let consumer = ctx
        .inject(
            "test.sdk-event-consumer",
            InjectSpec::none().require::<SdkEventConversionService<Event>>(),
            |consumer| async move {
                consumer.service_snapshot::<SdkEventConversionService<Event>>()?;
                Ok::<_, cordis_plugin_sdk::ServiceLookupError>(())
            },
        )
        .await
        .unwrap();
    assert_eq!(consumer.state().state, FiberState::Pending);
    let adapter = ctx.plugin(SdkEventAdapterPlugin, ()).await.unwrap();
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Active);
    let converter = ctx
        .get::<SdkEventConversionService<Event>>()
        .unwrap()
        .call(|service, _| service.0.clone())
        .unwrap();
    let heartbeat = event("server.heartbeat", json!({"interval_ms": 15000}));
    let Some(Event::EventServerHeartbeat(result)) = converter.convert(&heartbeat).unwrap() else {
        panic!("expected SDK heartbeat")
    };
    assert_eq!(result.id, heartbeat.id);
    assert_eq!(result.properties.interval_ms, 15000.0);
    assert!(
        converter
            .convert(&event("server.heartbeat", json!({})))
            .is_err()
    );

    let public = event("server.connected", json!({}));
    assert!(converter.can_convert(&public));
    assert!(
        matches!(converter.convert(&public), Ok(Some(Event::EventServerConnected(e))) if e.id == public.id)
    );
    assert!(
        converter
            .convert(&event("server.connected", json!("invalid properties")))
            .is_err()
    );
    let internal = event("config.change.review", Value::Null);
    assert!(!converter.can_convert(&internal));
    assert!(matches!(converter.convert(&internal), Ok(None)));
    consumer.dispose().await.unwrap();
    adapter.dispose().await.unwrap();
    assert!(ctx.get::<SdkEventConversionService<Event>>().is_err());
}

#[tokio::test]
async fn server_output_plugin_restores_legacy_dispatch_without_changing_business_properties() {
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
        json!({"requestID": "r", "extra": 9}),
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
    assert_eq!(wire.data["payload"]["properties"]["sessionID"], "s");
    assert_eq!(
        wire.data["payload"]["properties"]["parentSessionID"],
        "parent"
    );
    assert_eq!(wire.data["payload"]["properties"]["extra"], 9);
    assert_eq!(wire.data["payload"]["properties"]["requestId"], "r");
    assert_eq!(wire.data["payload"]["properties"]["requestID"], "r");
    assert_eq!(envelope, original);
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
    assert_eq!(connected.data, json!({"epoch": "epoch"}));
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
