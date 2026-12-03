use codeagent_plugin_sdk_integration::plugin::sdk_event_adapter::SdkEventAdapterPlugin;
use cordis_plugin_sdk::{FiberState, InjectSpec, Runtime};
use core_contracts::sse_event::ServerEvent;
use core_wire::events::event::Event;
use sdk_integration_contracts::services::sdk_event_conversion::SdkEventConversionService;
use serde_json::{Value, json};

fn event(kind: &str, payload: Value) -> ServerEvent {
    ServerEvent {
        id: "evt_epoch_7".into(),
        sequence: 7,
        event_type: kind.into(),
        payload,
        session_id: None,
        parent_session_id: None,
        source_id: None,
        source_sequence: None,
        created_at: "2026-12-03T00:00:00Z".into(),
        replay_strategy: Default::default(),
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
    let service = ctx
        .lookup_service::<SdkEventConversionService<Event>>()
        .unwrap();
    let converter = &service.0;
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
    assert!(
        ctx.lookup_service::<SdkEventConversionService<Event>>()
            .is_err()
    );
}
