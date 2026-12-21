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
    let connected: core_wire::events::server::EventServerConnected =
        serde_json::from_value(connected.data).unwrap();
    // 生产路径下 id 由转换入口按发射时刻生成：evt_connected_{Unix 毫秒}。
    let connected_at: u64 = connected
        .id
        .strip_prefix("evt_connected_")
        .expect("connected id carries the evt_connected_ prefix")
        .parse()
        .expect("connected id suffix is epoch millis");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(
        connected_at <= now && now - connected_at < 60_000,
        "connected id {} must be stamped near now {}",
        connected.id,
        now
    );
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
    let heartbeat: core_wire::events::server::EventServerHeartbeat =
        serde_json::from_value(heartbeat.data).unwrap();
    // 生产路径下 id 由转换入口按发射时刻生成：evt_heartbeat_{Unix 毫秒}。
    let emitted_at: u64 = heartbeat
        .id
        .strip_prefix("evt_heartbeat_")
        .expect("heartbeat id carries the evt_heartbeat_ prefix")
        .parse()
        .expect("heartbeat id suffix is epoch millis");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(
        emitted_at <= now && now - emitted_at < 60_000,
        "heartbeat id {} must be stamped near now {}",
        heartbeat.id,
        now
    );
    assert_eq!(heartbeat.properties.interval_ms, 15000.0);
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

/// SDV for permission events on the legacy output.
/// # Brief
/// Internal permission properties are converted to the SDK fields before the frame is built, the
/// session id comes from the envelope, and the result decodes as the SDK types.
#[tokio::test]
async fn server_output_converts_internal_permission_properties_to_sdk_fields() {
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
    let output = |event_type: &'static str, properties: serde_json::Value| {
        let event = PublicEventEnvelope::new(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
            event_type,
            "2026-12-08T02:08:00.407Z",
            properties,
        )
        .with_visibility(EnvelopeVisibility::Public)
        .with_session_id("s");
        service
            .call(move |service, _| {
                service.0.convert(&SseOutputFrame::Data {
                    event,
                    fact_id: "journal:1".into(),
                    parent_session_id: None,
                    global: false,
                })
            })
            .unwrap()
            .unwrap()
    };
    let asked = output(
        "permission.asked",
        json!({
            "request_id": "perm-1",
            "tool": "Bash",
            "input": { "command": "git status" },
            "patterns": [],
            "always": [],
            "call_id": "call-1",
            "message_id": "msg-1"
        }),
    );
    assert_eq!(asked.event, "permission.asked");
    assert_eq!(
        asked.data,
        json!({
            "id": "journal:1",
            "type": "permission.asked",
            "properties": {
                "id": "perm-1",
                "permission": "Bash",
                "patterns": [],
                "always": [],
                "metadata": { "command": "git status" },
                "tool": { "messageID": "msg-1", "callID": "call-1" },
                "sessionID": "s"
            }
        })
    );
    let sdk: core_wire::events::permission::EventPermissionAskedProperties =
        serde_json::from_value(asked.data["properties"].clone()).unwrap();
    assert_eq!(sdk.id, "perm-1");

    // 选择“始终允许”：第一条回复事件不带实际生效的回复，授权结果事件再带出来。
    let resolved = output(
        "permission.replied",
        json!({ "request_id": "perm-1", "outcome": "approved", "reply": "always", "revision": 3 }),
    );
    assert_eq!(
        resolved.data["properties"],
        json!({ "sessionID": "s", "requestID": "perm-1", "reply": "always" })
    );
    let effect = output(
        "permission.replied",
        json!({
            "request_id": "perm-1",
            "outcome": "applied",
            "effective_reply": "always",
            "revision": 4
        }),
    );
    assert_eq!(
        effect.data["properties"],
        json!({
            "sessionID": "s",
            "requestID": "perm-1",
            "reply": "always",
            "effective_reply": "always"
        })
    );
    let sdk: core_wire::events::permission::EventPermissionRepliedProperties =
        serde_json::from_value(effect.data["properties"].clone()).unwrap();
    assert_eq!(
        sdk.effective_reply,
        Some(core_wire::events::permission::EventPermissionRepliedPropertiesEffectiveReply::Always)
    );

    assert_eq!(
        output(
            "permission.timeout",
            json!({ "request_id": "perm-1", "reason": "wait timed out" })
        )
        .data["properties"],
        json!({ "requestId": "perm-1", "reason": "wait timed out" })
    );
    assert_eq!(
        output(
            "permission.mode_changed",
            json!({ "mode": "plan", "revision": 2 })
        )
        .data["properties"],
        json!({ "mode": "plan", "available": true, "sessionID": "s" })
    );
    assert_eq!(
        output(
            "permission.rules_updated",
            json!({ "allow_rules": {}, "deny_rules": { "session": ["read"] }, "ask_rules": {}, "revision": 5 })
        ).data["properties"],
        json!({
            "allowRules": {},
            "denyRules": { "session": ["read"] },
            "askRules": {},
            "sessionID": "s"
        })
    );
    adapter.dispose().await.unwrap();
}

#[tokio::test]
async fn model_events_use_the_bound_session_once_in_workspace_and_global_frames() {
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
    for (kind, expected) in [
        (
            "model.permission.lost",
            json!({"session_id":"bound","model":"m","reason":"permission_lost","message":"denied"}),
        ),
        (
            "model.permission.restored",
            json!({"session_id":"bound","model":"m"}),
        ),
        (
            "model.catalog.empty",
            json!({"session_id":"bound","reason":"catalog_fetch_failed","message":"unavailable"}),
        ),
        (
            "streaming.fallback",
            json!({"sessionID":"bound","message":"recovering"}),
        ),
    ] {
        for global in [false, true] {
            let mut source = expected.clone();
            if kind.starts_with("model.") {
                source.as_object_mut().unwrap().remove("session_id");
                source["model_request_id"] = json!("internal");
                if global {
                    source["session_id"] = json!("stale");
                    source["sessionID"] = json!("stale");
                }
            }
            let event = PublicEventEnvelope::new(
                "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
                kind,
                "2026-12-08T02:08:00.407Z",
                source,
            )
            .with_visibility(EnvelopeVisibility::Public)
            .with_session_id("bound")
            .with_workspace("D:/project");
            let frame = SseOutputFrame::Data {
                event,
                fact_id: "journal:1".into(),
                parent_session_id: None,
                global,
            };
            let wire = service
                .call(|service, _| service.0.convert(&frame))
                .unwrap()
                .unwrap();
            let payload = if global {
                &wire.data["payload"]
            } else {
                &wire.data
            };
            assert_eq!(wire.event, kind);
            assert_eq!(payload["type"], kind);
            assert_eq!(payload["properties"], expected);
            let _: core_wire::events::event::Event =
                serde_json::from_value(payload.clone()).unwrap();
        }
    }
}

#[tokio::test]
async fn deployment_catalog_events_keep_the_sdk_names_and_filter_internal_fields() {
    use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
    use core_wire::events::{
        catalog::EventCatalogModelUpdated, providers::EventProvidersRefreshed,
    };
    use sdk_integration_contracts::services::sse_output::{SseOutputFrame, SseOutputService};
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let adapter = ctx
        .plugin(PublicEventAdapterPlugin, Default::default())
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let service = ctx.get::<SseOutputService>().unwrap();
    let convert = |kind: &'static str, properties: serde_json::Value| {
        let event = PublicEventEnvelope::new("id", kind, "2026-12-08T02:08:00.407Z", properties)
            .with_visibility(EnvelopeVisibility::Public);
        service
            .call(|service, _| {
                service.0.convert(&SseOutputFrame::Data {
                    event,
                    fact_id: "journal:9".into(),
                    parent_session_id: None,
                    global: true,
                })
            })
            .unwrap()
    };
    let refresh = convert(
        "cac-llm/catalog.updated",
        json!({"changed_provider_ids":["private"]}),
    )
    .unwrap();
    assert_eq!(refresh.event, "providers.refreshed");
    assert_eq!(
        convert("cac-llm/public.catalog.updated", json!({}))
            .unwrap()
            .data,
        refresh.data
    );
    assert_eq!(
        refresh.data["payload"],
        json!({"id":"journal:9","type":"providers.refreshed","properties":{}})
    );
    let _: EventProvidersRefreshed =
        serde_json::from_value(refresh.data["payload"].clone()).unwrap();
    let update = json!({
        "revision": 7, "provider_id":"p", "model_id":"org/m", "enabled":true,
        "context_window":8192, "max_input_tokens":4096, "secret":"do-not-forward"
    });
    let wire = convert("cac-llm/catalog.model_updated", update.clone()).unwrap();
    assert_eq!(wire.event, "catalog.model.updated");
    assert_eq!(
        convert("cac-llm/public.catalog.model_updated", update.clone())
            .unwrap()
            .data,
        wire.data
    );
    assert!(wire.data["directory"].is_null());
    let payload = &wire.data["payload"];
    let _: EventCatalogModelUpdated = serde_json::from_value(payload.clone()).unwrap();
    assert_eq!(
        payload["properties"],
        json!({
            "revision":7.0,"model":{"id":"org/m","providerID":"p","enabled":true,"limit":{"context":8192,"input":4096}}
        })
    );
    // Old journal entries already have SDK names and must be replayed unchanged.
    for (kind, frame) in [
        ("providers.refreshed", refresh),
        ("catalog.model.updated", wire),
    ] {
        assert_eq!(
            convert(kind, frame.data["payload"]["properties"].clone())
                .unwrap()
                .data,
            frame.data
        );
    }
    let removed = convert(
        "cac-llm/catalog.model_updated",
        json!({
            "revision":8,"provider_id":"p","model_id":"org/m","enabled":false
        }),
    )
    .unwrap();
    assert_eq!(
        removed.data["payload"]["properties"]["model"],
        json!({"id":"org/m","providerID":"p","enabled":false})
    );
    for invalid in [json!(null), json!("7"), json!(9007199254740993_u64)] {
        let mut bad = update.clone();
        bad["revision"] = invalid;
        assert!(convert("cac-llm/catalog.model_updated", bad).is_err());
    }
}

#[tokio::test]
async fn model_conversions_validate_wire_properties_and_preserve_other_errors() {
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
    let convert = |kind: &'static str, properties: serde_json::Value| {
        let event = PublicEventEnvelope::new("id", kind, "2026-12-08T02:08:00.407Z", properties)
            .with_session_id("bound")
            .with_visibility(EnvelopeVisibility::Public);
        let frame = SseOutputFrame::Data {
            event,
            fact_id: "journal:1".into(),
            parent_session_id: None,
            global: false,
        };
        service
            .call(|service, _| service.0.convert(&frame))
            .unwrap()
    };
    // 新信封与旧投影在 SDK 出口保持同一种类型和属性。
    for (name, legacy, properties) in [
        (
            "cac-llm/public.session.model_permission_lost",
            "model.permission.lost",
            json!({"model":"m","reason":"permission_lost","message":"denied"}),
        ),
        (
            "cac-llm/public.session.model_permission_restored",
            "model.permission.restored",
            json!({"model":"m"}),
        ),
        (
            "cac-llm/public.catalog.empty",
            "model.catalog.empty",
            json!({"reason":"catalog_fetch_failed","message":"unavailable"}),
        ),
        (
            "cac-llm/public.retry.streaming_fallback",
            "streaming.fallback",
            json!({"recovery_mode":"non_streaming"}),
        ),
        (
            "cac-llm/public.session.model_result_ready",
            "sdk.message",
            json!({"kind":"failed","model_request_id":"id","error_code":"timeout","message":"timeout"}),
        ),
    ] {
        let wire = convert(name, properties.clone()).unwrap();
        assert_eq!(wire.event, legacy);
        assert_eq!(wire.data, convert(legacy, properties).unwrap().data);
    }
    for name in [
        "cac-llm/public.session.retry_scheduled",
        "cac-llm/public.session.model_result_ready",
        "cac-llm/public.retry.streaming_fallback",
    ] {
        assert!(convert(name, json!({})).is_err(), "{name}");
    }
    let reply = convert(
        "sdk.message",
        json!({
            "kind": "reply", "model_request_id": "request", "model_id": "model",
            "message_id": "reply", "content": [
                {"type": "text", "text": "answer"},
                {"type":"tool_use", "id":"tool-1", "name":"read", "input":{"file":"example"}}
            ], "stop_reason":"tool_use","input_tokens":10,"output_tokens":2,"cached_input_tokens":1
        }),
    )
    .unwrap();
    let _: core_wire::events::sdk::EventSdkMessage =
        serde_json::from_value(reply.data.clone()).unwrap();
    let props = &reply.data["properties"];
    assert_eq!(props["sessionID"], "bound");
    assert_eq!(props["message"]["type"], "assistant");
    assert_eq!(props["message"]["uuid"], "reply");
    assert_eq!(
        props["message"]["message"]["content"][1]["input"]["file"],
        "example"
    );
    assert_eq!(
        props["message"]["message"]["usage"]["cache_read_input_tokens"],
        1
    );
    let failure = convert("sdk.message",json!({
        "kind":"failed", "model_request_id":"request", "error_code":"timeout","message":"timeout"
    })).unwrap();
    let _: core_wire::events::sdk::EventSdkMessage =
        serde_json::from_value(failure.data.clone()).unwrap();
    assert_eq!(failure.data["properties"]["message"]["uuid"], "request");
    assert_eq!(
        failure.data["properties"]["message"]["type"],
        "assistant_error"
    );
    assert_eq!(
        failure.data["properties"]["message"]["error_code"],
        "timeout"
    );
    for (kind, input) in [
        ("sdk.message", json!({"kind":"bad"})),
        (
            "sdk.message",
            json!({"kind":"reply", "model_request_id":"missing-fields"}),
        ),
        (
            "model.permission.lost",
            json!({"reason":"typo","model":"m","message":"x"}),
        ),
        ("model.permission.restored", json!({})),
        (
            "model.catalog.empty",
            json!({"reason":"catalog_fetch_failed","message":42}),
        ),
        (
            "session.error",
            json!({"kind":"model_retry_scheduled","retry_number":"1"}),
        ),
        ("streaming.fallback", json!({"recovery_mode":"typo"})),
    ] {
        assert!(convert(kind, input).is_err());
    }
    for (kind, properties) in [
        (
            "session.error",
            json!({"sessionID":"bound","retry":false,"final":true}),
        ),
        (
            "session.error",
            json!({"sessionID":"bound","retry":true,"final":false,"attempt":1}),
        ),
        (
            "sdk.message",
            json!({"sessionID":"bound","message":{"type":"assistant"}}),
        ),
    ] {
        assert_eq!(
            convert(kind, properties.clone()).unwrap().data["properties"],
            properties
        );
    }
    let retry=convert("session.error",json!({
        "kind":"model_retry_scheduled","error_category":"rate_limited","retry_number":2,"max_retries":4,"delay_ms":500,
        "model_request_id":"private","raw_error":"internal"
    })).unwrap();
    let scheduled = convert(
        "cac-llm/public.session.retry_scheduled",
        json!({
            "error_category":"rate_limited","retry_number":2,"max_retries":4,"delay_ms":500
        }),
    )
    .unwrap();
    assert_eq!(scheduled.event, "session.error");
    assert_eq!(scheduled.data, retry.data);
    let typed: core_wire::events::session::EventSessionError =
        serde_json::from_value(retry.data.clone()).unwrap();
    assert_eq!(typed.properties.attempt, Some(2.0));
    assert_eq!(typed.properties.max_retries, Some(4.0));
    assert_eq!(typed.properties.retry_delay_ms, Some(500.0));
    assert_eq!(typed.properties.retry, Some(true));
    assert_eq!(typed.properties.field_final, Some(false));
    assert_eq!(typed.properties.session_id.as_deref(), Some("bound"));
    assert!(!retry.data.to_string().contains("private"));
    assert!(!retry.data.to_string().contains("internal"));
    let fallback = convert(
        "streaming.fallback",
        json!({"recovery_mode":"non_streaming","model_request_id":"secret"}),
    )
    .unwrap();
    assert_eq!(
        fallback.data["properties"],
        json!({"message":"正在恢复生成","sessionID":"bound"})
    );
    let _: core_wire::events::streaming::EventStreamingFallback =
        serde_json::from_value(fallback.data).unwrap();
}
