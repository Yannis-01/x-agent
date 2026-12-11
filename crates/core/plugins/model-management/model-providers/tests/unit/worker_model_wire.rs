use super::*;

#[test]
fn normalized_payload_preserves_context_role_and_allowances() {
    let messages = [
        KernelMessage::System("system".into()),
        KernelMessage::RetrievedContext("context".into()),
        KernelMessage::User("prompt".into()),
    ];
    let payload = encode(&KernelModelRequest {
        messages: &messages,
        remaining_tokens: 12,
        remaining_cost_micros: 0,
    })
    .unwrap();
    let actual: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(
        actual,
        serde_json::json!({
            "messages": [{"System": "system"}, {"RetrievedContext": "context"}, {"User": "prompt"}],
            "remaining_tokens": 12,
            "remaining_cost_micros": 0
        })
    );
}

#[test]
fn invalid_usage_never_returns_an_action_and_valid_text_stays_opaque() {
    let reply = |cost, cached| {
        let mut reply = MeasuredText {
            text: r#"{"type":"tool","name":"shell"}"#.into(),
            usage: Default::default(),
        };
        reply.usage.input_tokens = 2;
        reply.usage.output_tokens = 1;
        reply.usage.cached_tokens = cached;
        reply.usage.estimated_cost = cost;
        reply
    };
    assert!(matches!(
        decode_reply(reply(f64::NAN, 0)),
        Err(ErrorCategory::Validation)
    ));
    assert!(matches!(
        decode_reply(reply(1.0, 0)),
        Err(ErrorCategory::Validation)
    ));
    assert!(matches!(
        decode_reply(reply(0.0, 3)),
        Err(ErrorCategory::Validation)
    ));
    let validated = decode_reply(reply(0.0, 1)).unwrap();
    assert_eq!(validated.usage.cached_input_tokens, 1);
    assert!(matches!(validated.action, ModelAction::Final(text) if text.contains("shell")));
}

#[test]
fn read_only_provider_rejects_tool_messages() {
    let messages = [KernelMessage::ToolResult {
        call_id: "test".into(),
        feedback: core_contracts::TextToolFeedback::Denied,
    }];
    assert!(matches!(
        encode(&KernelModelRequest {
            messages: &messages,
            remaining_tokens: 20,
            remaining_cost_micros: 0,
        }),
        Err(ErrorCategory::Validation)
    ));
}

#[test]
fn full_raw_context_fits_model_wire_allowance_even_with_json_expansion() {
    let encode_context = |messages: &[KernelMessage]| {
        encode(&KernelModelRequest {
            messages,
            remaining_tokens: 64000,
            remaining_cost_micros: 0,
        })
    };
    let escaped = [KernelMessage::User("\u{0}".repeat(MAX_CONTEXT_BYTES - 1))];
    let payload = encode_context(&escaped).unwrap();
    assert!(payload.len() > MAX_CONTEXT_BYTES);
    assert!(payload.len() <= MAX_MODEL_INPUT_BYTES);

    // 每条空消息仍占一字节，检查最大消息数产生的 JSON 容器开销。
    let maximum_messages = vec![KernelMessage::RetrievedContext(String::new()); MAX_CONTEXT_BYTES];
    let payload = encode_context(&maximum_messages).unwrap();
    assert!(payload.len() > MAX_CONTEXT_BYTES);
    assert!(payload.len() <= MAX_MODEL_INPUT_BYTES);
    let oversized = [KernelMessage::User("x".repeat(MAX_CONTEXT_BYTES))];
    assert_eq!(
        encode_context(&oversized),
        Err(ErrorCategory::ResourceExhausted)
    );
}
