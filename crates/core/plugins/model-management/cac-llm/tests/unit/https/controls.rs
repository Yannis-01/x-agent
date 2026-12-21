//! Exercise the final HTTP body after route selection, overrides and protocol encoding.
use super::*;
use model_access_contracts::inference::{
    CacheControl, CacheTtl, FastMode, JsonFormat, TaskBudget, ToolChoice, ToolSchema,
};

fn request() -> AdapterCall {
    AdapterCall {
        messages: vec![AdapterMessage {
            role: Role::User,
            content: MessageContent::Text("JSON".into()),
        }],
        system: vec![],
        tools: vec![ToolSchema {
            name: "Read".into(),
            description: None,
            input_schema: json!({"type":"object"}),
            cache_control: None,
            allowed_callers: None,
            defer_loading: None,
            eager_input_streaming: None,
            strict: Some(true),
        }],
        metadata: Default::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: Default::default(),
    }
}

fn options() -> CallControls {
    let mut options = CallControls::default();
    options.transport = Some(TransportPreference::NonStream);
    options
}

#[tokio::test]
async fn named_tool_and_schema_use_the_selected_protocol_envelope() {
    for profile in ["openai-chat", "openai-responses"] {
        let gateway = Fixture::gateway(profile, None, vec![]).await;
        let mut controls = options();
        controls.tool_choice = Some(ToolChoice::Tool {
            name: "Read".into(),
            disable_parallel_tool_use: Some(true),
        });
        let schema = json!({"name":"result","strict":true,"description":"test","schema":{"type":"object","properties":{},"additionalProperties":false}});
        let nested = json!({"type":"json_schema","json_schema":schema});
        let mut flat = schema.clone();
        flat["type"] = "json_schema".into();
        for format in [nested.clone(), flat.clone()] {
            controls.output_format = Some(JsonFormat(format));
            let chunks = gateway.send_with("low", controls.clone(), request()).await;
            success(&chunks);
            assert!(reason(&chunks).is_none());
            let body = gateway.requests.lock().unwrap().pop().unwrap();
            assert_eq!(body["parallel_tool_calls"], false);
            if profile == "openai-chat" {
                assert_eq!(
                    body["tool_choice"],
                    json!({"type":"function","function":{"name":"Read"}})
                );
                assert_eq!(body["response_format"], nested);
                assert!(body.get("text").is_none());
                assert_eq!(body["tools"][0]["function"]["strict"], true);
            } else {
                assert_eq!(
                    body["tool_choice"],
                    json!({"type":"function","name":"Read"})
                );
                assert_eq!(body["text"]["format"], flat);
                assert!(body.get("response_format").is_none());
                assert_eq!(body["tools"][0]["strict"], true);
            }
        }
    }
}

#[tokio::test]
async fn default_omission_and_explicit_tool_modes_reach_the_gateway() {
    for profile in ["openai-chat", "openai-responses"] {
        let gateway = Fixture::gateway(profile, None, vec![]).await;
        let default_parallel = (profile == "openai-responses").then_some(true);
        for (choice, expected, parallel) in [
            (None, None, default_parallel),
            (
                Some(ToolChoice::Auto {
                    disable_parallel_tool_use: None,
                }),
                Some("auto"),
                default_parallel,
            ),
            (Some(ToolChoice::None), Some("none"), default_parallel),
            (
                Some(ToolChoice::Any {
                    disable_parallel_tool_use: Some(false),
                }),
                Some("required"),
                Some(true),
            ),
        ] {
            let mut controls = options();
            controls.tool_choice = choice;
            success(&gateway.send_with("low", controls, request()).await);
            let body = gateway.requests.lock().unwrap().pop().unwrap();
            assert_eq!(body.get("tool_choice").cloned(), expected.map(Value::from));
            assert_eq!(
                body.get("parallel_tool_calls").cloned(),
                parallel.map(Value::from)
            );
            assert!(body.get("response_format").is_none() && body.get("text").is_none());
        }
        let mut call = request();
        call.tools.clear();
        let mut controls = options();
        let format = json!({"type":"json_object"});
        controls.output_format = Some(JsonFormat(format.clone()));
        success(&gateway.send_with("low", controls, call).await);
        let body = gateway.requests.lock().unwrap().pop().unwrap();
        assert!(body.get("tools").is_none() && body.get("parallel_tool_calls").is_none());
        let path = if profile == "openai-chat" {
            "/response_format"
        } else {
            "/text/format"
        };
        assert_eq!(body.pointer(path), Some(&format));
    }
}

#[tokio::test]
async fn invalid_constraints_do_not_make_an_http_attempt() {
    for profile in ["openai-chat", "openai-responses"] {
        let gateway = Fixture::gateway(profile, None, vec![]).await;
        let mut invalid = Vec::new();
        for format in [
            json!({"type":"unknown"}),
            json!({"type":"json_schema","schema":{}}),
            json!({"type":"json_schema","name":"test","schema":[]}),
            json!({"type":"json_schema","json_schema":{"name":"n","schema":{}},"strict":true}),
            json!({"type":"json_object","model":"override"}),
        ] {
            let mut controls = options();
            controls.output_format = Some(JsonFormat(format));
            invalid.push((controls, request()));
        }
        let mut controls = options();
        controls.tool_choice = Some(ToolChoice::Tool {
            name: "Read".into(),
            disable_parallel_tool_use: None,
        });
        let mut unknown = request();
        unknown.tools[0].name = "Other".into();
        invalid.push((controls.clone(), unknown));
        let mut duplicate = request();
        duplicate.tools.push(duplicate.tools[0].clone());
        invalid.push((controls, duplicate));
        let mut empty = request();
        empty.tools.clear();
        let mut any = options();
        any.tool_choice = Some(ToolChoice::Any {
            disable_parallel_tool_use: None,
        });
        invalid.push((any, empty));
        let mut restricted = request();
        restricted.tools[0].allowed_callers = Some(vec!["limited".into()]);
        invalid.push((options(), restricted));
        let mut budget = request();
        budget.task_budget = Some(TaskBudget {
            total: 10,
            remaining: None,
        });
        invalid.push((options(), budget));
        for (controls, call) in invalid {
            let chunks = gateway.send_with("low", controls, call).await;
            assert!(
                matches!(chunks.last(),Some(Chunk::Finish(Err(failure))) if failure.category==ErrorCategory::Validation)
            );
        }
        assert!(gateway.requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn optional_hints_are_reported_without_inventing_wire_fields() {
    for profile in ["openai-chat", "openai-responses"] {
        let gateway = Fixture::gateway(profile, None, vec![]).await;
        let mut call = request();
        call.tools[0].cache_control = Some(CacheControl {
            ttl: CacheTtl::FiveMinutes,
        });
        call.tools[0].defer_loading = Some(true);
        call.tools[0].eager_input_streaming = Some(true);
        let mut controls = options();
        controls.speed = Some(FastMode::Fast);
        controls.enable_prompt_caching = Some(true);
        let chunks = gateway.send_with("low", controls, call).await;
        success(&chunks);
        let body = gateway.requests.lock().unwrap().pop().unwrap();
        for hint in [
            "speed",
            "prompt_caching",
            "cache_control",
            "defer_loading",
            "eager_input_streaming",
        ] {
            assert!(
                chunks
                    .iter()
                    .any(|chunk| matches!(chunk,Chunk::Extension{kind,payload,..}
                if kind=="control.degraded" && payload["control"]==hint))
            );
            assert!(!body.to_string().contains(hint));
        }
    }
}

#[tokio::test]
async fn provider_extensions_reach_both_gateways_without_overriding_controls() {
    use model_providers_contracts::model_defaults::RequestExtensions;
    for profile in ["openai-chat", "openai-responses"] {
        let mut gateway = Fixture::gateway(profile, None, vec![]).await;
        gateway.provider.extensions = Some(Arc::new(RequestExtensions {
            body: serde_json::from_value(json!({
                "top_k":9,"tool_stream":true,"tools":[],"stream":true,"model":"wrong",
                "tool_choice":"required","text":{},"input":[],"messages":[],"response_format":{},
                "max_tokens":1,"max_output_tokens":1,"metadata":{}
            }))
            .unwrap(),
            metadata: serde_json::from_value(json!({"session_id":"wrong","origin":"fixture"}))
                .unwrap(),
            metadata_passthrough: true,
            ..Default::default()
        }));
        let mut controls = options();
        controls.tool_choice = Some(ToolChoice::None);
        controls.output_format = Some(JsonFormat(json!({"type":"json_object"})));
        success(&gateway.send_with("low", controls, request()).await);
        let body = gateway.requests.lock().unwrap().pop().unwrap();
        assert_eq!(body["top_k"], 9);
        assert_eq!(body["tool_stream"], true);
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        assert_eq!(body["tool_choice"], "none");
        assert_eq!(body["model"], "hy4");
        assert_eq!(body["stream"], false);
        let user: Value =
            serde_json::from_str(body["metadata"]["user_id"].as_str().unwrap()).unwrap();
        assert_eq!(user, json!({"origin":"fixture","session_id":"session"}));
        let (messages, format) = if profile == "openai-chat" {
            ("messages", "/response_format/type")
        } else {
            ("input", "/text/format/type")
        };
        assert!(!body[messages].as_array().unwrap().is_empty());
        assert_eq!(body.pointer(format).unwrap(), "json_object");
        assert_ne!(body["max_tokens"], 1);
        assert_ne!(body["max_output_tokens"], 1);
    }
}
