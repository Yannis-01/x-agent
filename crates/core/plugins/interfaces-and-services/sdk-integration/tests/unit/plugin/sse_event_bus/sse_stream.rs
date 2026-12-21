use super::super::service::SseEventBusBackend;
use super::*;
use crate::sse_event_bus::{EventBus, PublicEventCatalog};
use axum::{body::BodyDataStream, response::IntoResponse};
use core_contracts::sse_event::EventAppendInput;
use futures_util::StreamExt;
use sdk_integration_contracts::services::sse_output::{SseOutputError, SseWireFrame};
use serde_json::{Value, json};
use std::sync::Mutex;

fn bus() -> SseEventBusService {
    let backend = EventBus::new(Default::default()).unwrap();
    for number in 1..=3 {
        backend
            .append_with_observer(
                None,
                format!("demo:{number}"),
                time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
                EventAppendInput::new(
                    "demo.updated",
                    None,
                    json!({"number": number}),
                ),
                None,
            )
            .unwrap();
    }
    SseEventBusService::new(backend).with_catalog(PublicEventCatalog::default())
}

async fn next(body: &mut BodyDataStream) -> String {
    let bytes = tokio::time::timeout(Duration::from_secs(3), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn data(frame: &str) -> Value {
    serde_json::from_str(
        frame
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn unadapted_bus_outputs_standard_envelopes_with_untouched_properties() {
    let bus = bus();
    let expected = bus
        .journal()
        .read(&EventView::global(None), 0, 3)
        .unwrap()
        .records[0]
        .public_event()
        .unwrap();
    let mut body = create_global_sse_stream(
        bus,
        SseStreamOptions {
            after: Some(0),
            ..Default::default()
        },
    )
    .into_response()
    .into_body()
    .into_data_stream();
    assert!(next(&mut body).await.contains("event: server.connected"));
    let frame = next(&mut body).await;
    assert!(frame.contains("event: demo.updated\n"), "{frame}");
    assert!(frame.contains("id: "));
    let event = data(&frame);
    assert_eq!(event, serde_json::to_value(expected).unwrap());
    assert_eq!(event["visibility"], "public");
    assert_eq!(event["version"], "v1");
    assert_eq!(event["properties"], json!({"number": 1}));
    assert!(event.get("id").is_none());
    assert!(event.get("meta").is_none());
}

#[tokio::test]
async fn standard_exit_preserves_the_protocol_envelope_and_business_owned_properties() {
    use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
    let envelope = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "agent-runtime/loop.tool_call_completed",
        "2026-12-08T02:08:00.407Z",
        json!({
            "session_id": "business-session", "sessionID": "business-owned",
            "requestID": "request", "tool": "read", "extra": {"nested": [1, 2]}
        }),
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_source("agent-runtime")
    .with_session_id("s")
    .with_workspace("/a")
    .with_tags(std::collections::BTreeMap::from([(
        "channel".into(),
        "primary".into(),
    )]));
    let backend = EventBus::new(Default::default()).unwrap();
    backend
        .append_publication(
            Some("/a".into()),
            "native-envelope".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::from_envelope(envelope.clone()),
        )
        .unwrap();
    let mut body = create_global_sse_stream(
        SseEventBusService::new(backend),
        SseStreamOptions {
            after: Some(0),
            ..Default::default()
        },
    )
    .into_response()
    .into_body()
    .into_data_stream();
    next(&mut body).await;
    let frame = next(&mut body).await;
    assert!(frame.contains("event: agent-runtime/loop.tool_call_completed\n"));
    let output = data(&frame);
    assert_eq!(output, serde_json::to_value(envelope).unwrap());
    assert_eq!(output["properties"]["sessionID"], "business-owned");
    assert!(output["properties"].get("requestId").is_none());
    assert!(output.get("payload").is_none());
    assert!(output.get("directory").is_none());
}

#[tokio::test]
async fn failed_conversion_never_sends_later_records_or_checkpoint() {
    for failure in ["error", "unavailable", "panic", "invalid_frame"] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let observed = seen.clone();
        let output = Arc::new(move |frame: &SseOutputFrame| {
            if let SseOutputFrame::Data { event, .. } = frame {
                let number = event.properties["number"].as_u64().unwrap();
                observed.lock().unwrap().push(number);
                if number == 2 {
                    match failure {
                        "error" => return Err(SseOutputError::ConversionFailed),
                        "unavailable" => return Err(SseOutputError::Unavailable),
                        "panic" => panic!("controlled adapter failure"),
                        _ => {
                            return Ok(SseWireFrame {
                                event: "bad\nevent".into(),
                                data: json!({}),
                            });
                        }
                    }
                }
            }
            Ok(encode::standard(frame))
        });
        let mut frames = Box::pin(open_stream(
            bus().with_output(Some(output)),
            SseStreamOptions {
                after: Some(0),
                ..Default::default()
            },
            true,
        ));
        assert!(frames.next().await.unwrap().is_ok());
        assert!(frames.next().await.unwrap().is_ok());
        assert!(frames.next().await.unwrap().is_err());
        assert!(frames.next().await.is_none());
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
    }
}

#[tokio::test]
async fn independent_connections_replay_the_same_fact_identity_in_order() {
    let bus = bus();
    let mut bodies = Vec::new();
    for _connection in 0..2 {
        bodies.push(
            create_global_sse_stream(
                bus.clone(),
                SseStreamOptions {
                    after: Some(0),
                    ..Default::default()
                },
            )
            .into_response()
            .into_body()
            .into_data_stream(),
        );
    }
    let mut outputs = Vec::new();
    for body in &mut bodies {
        next(body).await;
        let mut events = Vec::new();
        for expected in 1..=3 {
            let frame = next(body).await;
            let event = data(&frame);
            assert_eq!(event["properties"]["number"], expected);
            events.push(event);
        }
        let checkpoint = next(body).await;
        assert!(checkpoint.contains("event: server.checkpoint"));
        assert_eq!(data(&checkpoint)["replayComplete"], true);
        outputs.push(events);
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[tokio::test]
async fn sdk_replay_skips_invalid_properties_and_delivers_the_next_business_event() {
    use crate::plugin::sdk_event_adapter::PublicEventAdapterPlugin;
    use cordis_plugin_sdk::Runtime;
    use sdk_integration_contracts::services::sse_output::SseOutputService;

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = ctx
        .plugin(PublicEventAdapterPlugin, Default::default())
        .await
        .unwrap();
    plugin.ready().await.unwrap();
    let output = ctx
        .get::<SseOutputService>()
        .unwrap()
        .call(|s, _| s.0.clone())
        .unwrap();
    let backend = EventBus::new(Default::default()).unwrap();
    backend
        .append_with_observer(
            None,
            "legacy:permission".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new(
                "permission.timeout",
                None,
                json!({"requestID":"old"}),
            ),
            None,
        )
        .unwrap();
    let mut input =
        EventAppendInput::new("demo.updated", Some("child".into()), json!({"extra": [9]}));
    input.parent_session_id = Some("parent".into());
    let valid = backend
        .append_publication(
            Some("/a".into()),
            "valid".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            input,
        )
        .unwrap();
    let bus = SseEventBusService::new(backend)
        .with_output(Some(Arc::new(move |frame| output.convert(frame))));
    let mut body = create_global_sse_stream(
        bus,
        SseStreamOptions {
            after: Some(0),
            cursor_frames: Some(false),
            ..Default::default()
        },
    )
    .into_response()
    .into_body()
    .into_data_stream();
    assert!(next(&mut body).await.contains("event: server.connected"));
    let frame = next(&mut body).await;
    assert!(frame.contains("event: demo.updated"));
    assert_eq!(
        data(&frame)["payload"],
        json!({"id":valid.event.id, "type":"demo.updated", "properties":{"extra":[9], "sessionID":"child", "parentSessionID":"parent"}})
    );
}

#[test]
fn ut_stream_limits_partition_bytes_and_bound_encoded_frames() {
    let bus = bus();
    let mut limits = bus.limits();
    assert_eq!(limits.connection_limit * limits.page_bytes(), 16 << 20);
    limits.connection_limit = 0;
    limits.pending_frames = 0;
    limits.max_frame_bytes = 0;
    bus.set_stream_limits(limits);
    let limits = bus.limits();
    assert_eq!(limits.connection_limit, 1);
    assert_eq!(limits.pending_frames, 1);
    assert_eq!(limits.max_frame_bytes, 4096);
    let record = SseWireFrame {
        event: "event".into(),
        data: json!({"text": "x".repeat(4096)}),
    };
    assert!(
        matches!(encode::frame(&record, Some("position"), limits.max_frame_bytes), Err(e) if e.kind() == io::ErrorKind::FileTooLarge)
    );
}

#[test]
fn ut_connection_admission_preserves_room_for_a_legal_frame() {
    let bus = bus();
    let mut limits = bus.limits();
    limits.global_pending_bytes = 1 << 20;
    limits.connection_limit = 4096;
    bus.set_stream_limits(limits);
    assert_eq!(bus.limits().connection_limit, 4);
    assert!(bus.limits().page_bytes() >= limits.max_frame_bytes as u64);
    let held: Vec<_> = (0..4).map(|_| bus.stream_registration().unwrap()).collect();
    assert!(bus.stream_registration().is_err());
    drop(held);
    assert!(bus.stream_registration().is_ok());
}

fn sdk_frame(frame: &SseOutputFrame) -> Result<SseWireFrame, SseOutputError> {
    let SseOutputFrame::Data {
        event,
        fact_id,
        global,
        ..
    } = frame
    else {
        return Ok(encode::standard(frame));
    };
    let data = json!({"id":fact_id,"type":event.r#type,"properties":event.properties});
    Ok(SseWireFrame {
        event: event.r#type.clone(),
        data: if *global {
            json!({"directory":event.workspace,"payload":data})
        } else {
            data
        },
    })
}

#[tokio::test]
async fn replay_uses_first_publish_context_not_subscriber_and_preserves_legacy_frames() {
    use agent_observation::Context;
    use core_runtime_services::http_server::SSE_TRACE_NEGOTIATED;
    use core_wire::events::sse::{GlobalSseDataFrame, SseDataFrame};
    let backend = EventBus::new(Default::default()).unwrap();
    let publisher = Context::root("test", "publish");
    let subscriber = Context::root("test", "subscribe");
    let issued_at = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
    for source in [&publisher, &subscriber] {
        source
            .in_scope(|| {
                backend.append_publication(
                    Some("/w".into()),
                    "same-key".into(),
                    issued_at,
                    EventAppendInput::new(
                        "session.completed",
                        Some("s1".into()),
                        json!({"sessionID":"s1", "promptID":"p1", "reason":"completed"}),
                    ),
                )
            })
            .unwrap();
    }
    let bus = SseEventBusService::new(backend).with_output(Some(Arc::new(sdk_frame)));
    for global in [false, true] {
        let mut legacy = None;
        for negotiated in [false, true] {
            let stream = subscriber.in_scope(|| {
                SSE_TRACE_NEGOTIATED.sync_scope(negotiated, || {
                    open_stream(
                        bus.clone(),
                        SseStreamOptions {
                            after: Some(0),
                            routing: EventRouting {
                                workspace: Some("/w".into()),
                            },
                            cursor_frames: Some(true),
                            ..Default::default()
                        },
                        global,
                    )
                })
            });
            let mut body = Sse::new(stream)
                .into_response()
                .into_body()
                .into_data_stream();
            let connected = next(&mut body).await;
            assert!(connected.contains("server.connected") && !connected.contains("metadata"));
            let frame = data(&next(&mut body).await);
            let mut decoded = if global {
                serde_json::from_value::<GlobalSseDataFrame>(frame)
                    .unwrap()
                    .payload
            } else {
                serde_json::from_value::<SseDataFrame>(frame).unwrap()
            };
            if negotiated {
                let metadata = decoded.metadata.take().unwrap();
                assert_eq!(metadata.traceparent, publisher.traceparent());
                assert_eq!(Some(decoded), legacy);
            } else {
                assert!(decoded.metadata.is_none());
                legacy = Some(decoded);
            }
            let checkpoint = next(&mut body).await;
            assert!(checkpoint.contains("server.checkpoint") && !checkpoint.contains("metadata"));
        }
    }
}

#[tokio::test]
async fn subscription_context_is_active_on_body_poll_and_restored_on_disconnect() {
    let parent = agent_observation::Context::root("test", "request");
    let expected = parent.span_id().to_owned();
    let bus = bus().with_output(Some(Arc::new(move |frame| {
        let active = agent_observation::current_context().unwrap();
        assert_eq!(active.parent_span_id(), Some(expected.as_str()));
        Ok(encode::standard(frame))
    })));
    let mut stream =
        Box::pin(parent.in_scope(|| open_stream(bus.clone(), Default::default(), true)));
    stream.next().await.unwrap().unwrap();
    assert!(agent_observation::current_context().is_none());
    drop(stream);
    assert_eq!(bus.observation().active_streams, 0);
}

#[test]
fn optional_trace_metadata_never_breaks_a_legal_frame_budget() {
    let wire = SseWireFrame {
        event: "session.idle".into(),
        data: json!({"id":"journal:1", "type":"session.idle", "properties":{"sessionID":"s"}}),
    };
    let max = wire.event.len() + wire.data.to_string().len() + 16;
    let parent = agent_observation::TraceParent::root().to_string();
    assert!(encode::traced_frame(wire, false, &parent, None, max).is_ok());
}
