use super::*;
use serde_json::json;
use std::time::{Duration, Instant};

fn fields(value: Value) -> Fields {
    value.as_object().unwrap().clone()
}

fn encoded(options: &RequestExtensions, session: Option<&str>) -> Value {
    let mut context = CallContext::new(
        "req".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "owner".into(),
    );
    context.session_id = session.map(Into::into);
    let mut body = br#"{"model":"current","stream":true,"custom":1}"#.to_vec();
    apply(&mut body, options, &context).unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn provider_wins_over_environment_and_protected_fields_cannot_be_injected() {
    let config = fields(json!({"top_k":9,"tool_stream":true,"custom":3}));
    let mut env = fields(json!({"top_k":1, "extension": {"enabled":true}}));
    for key in [
        "model",
        "modelId",
        "messages",
        "input",
        "instructions",
        "system",
        "tools",
        "tool_choice",
        "parallel_tool_calls",
        "stream",
        "stream_options",
        "max_tokens",
        "max_output_tokens",
        "max_completion_tokens",
        "metadata",
        "user_id",
        "response_format",
        "text",
        "store",
        "toolChoice",
        "safety_identifier",
        "reasoning",
        "temperature",
        "top_p",
        "previous_response_id",
    ] {
        env.insert(key.into(), json!(false));
    }
    let body = merge(&config, Some(json!(env).to_string()), true);
    let options = RequestExtensions {
        body,
        ..Default::default()
    };
    assert_eq!(
        encoded(&options, None),
        json!({
            "model":"current","stream":true,"custom":1,"top_k":9,"tool_stream":true,"extension":{"enabled":true}
        })
    );
}

#[test]
fn metadata_is_opt_in_and_uses_only_the_current_session() {
    let mut options = RequestExtensions {
        metadata: fields(
            json!({"region":"sample","session_id":"fake","device_id":"fake","account_uuid":"fake",
            "nested":[{"apiKey":"hidden"}],"credential":"hidden","other":"Bearer hidden","userId":"fake"}),
        ),
        ..Default::default()
    };
    assert!(encoded(&options, Some("a")).get("metadata").is_none());
    options.metadata_passthrough = true;
    for session in [Some("a"), Some("b"), None] {
        let value = encoded(&options, session);
        let inner: Value =
            serde_json::from_str(value["metadata"]["user_id"].as_str().unwrap()).unwrap();
        let mut expected = json!({"region":"sample"});
        if let Some(id) = session {
            expected["session_id"] = id.into();
        }
        assert_eq!(inner, expected);
    }
}

#[test]
fn malformed_or_non_object_env_extensions_are_ignored_independently() {
    for raw in ["[]", "[1]", "null", "true", "42", "{", "invalid"] {
        for body in [true, false] {
            assert!(merge(&Fields::new(), Some(raw.into()), body).is_empty());
        }
    }
    assert_eq!(
        merge(
            &fields(json!({"origin":"provider"})),
            Some(r#"{"origin":"env","tag":3}"#.into()),
            false
        ),
        fields(json!({"origin":"provider","tag":3}))
    );
}
