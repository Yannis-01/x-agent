//! 真实本机 HTTP + 已绑定的模型路由，按适配器最终发送的 JSON 验证回退。
use super::*;
use crate::{CodecRegistry, ScopedModelRuntime, agent_model_config::AgentModelConfigs};
use agent_runtime_contracts::{
    execution_and_scheduling::{AgentContext, AgentPresenterEffort},
    services::execution_and_scheduling::events::AgentLoopStart,
};
use axum::{Json, Router, response::IntoResponse, routing::post};
use cac_llm_contracts::{ModelRequestBeforeArgs, ModelRequestBeforeEvent, services::RequestLog};
use cordis_plugin_sdk::{FiberHandle, InjectSpec, Listener, Runtime, ServiceRef};
use core_contracts::{ModelProviderInfo, ModelRef};
use core_runtime_services::llm::SessionModelFallback;
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallControls, CallPurpose, Chunk, ChunkStream, EffortValue,
    LlmRuntimeApi, MessageContent, PrepareCallOptions, Role, TransportPreference,
};
use model_providers_contracts::model_defaults::ThinkingFormat;
use serde_json::{Value, json};
use std::{num::NonZeroU32, sync::Mutex, time::Instant};
use tokio::net::TcpListener;

#[path = "controls.rs"]
mod controls;

struct Route(HttpsModelProvider, u32);
impl ModelAdapter for Route {
    fn model_capabilities(&self) -> core_contracts::ModelCapabilities {
        self.0.model_capabilities()
    }

    fn protocol_profile(&self) -> Option<&str> {
        self.0.protocol_profile()
    }
    fn retry_max_attempts(&self) -> NonZeroU32 {
        NonZeroU32::new(self.1).unwrap()
    }
    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        ModelAdapter::stream(&self.0, request, context)
    }
    fn stream_structured(
        &self,
        call: AdapterCall,
        context: CallContext,
        limit: u64,
    ) -> Result<ChunkStream, ErrorCategory> {
        self.0.stream_structured(call, context, limit)
    }
}

struct Fixture {
    provider: HttpsModelProvider,
    requests: Arc<Mutex<Vec<Value>>>,
    server: tokio::task::JoinHandle<()>,
    attempts: u32,
    host_limit: Option<NonZeroU32>,
    logger: Option<ServiceRef<RequestLog>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new(format: Option<ThinkingFormat>, errors: Vec<(u16, Value)>) -> Self {
        Self::gateway("openai-chat", format, errors).await
    }
    async fn gateway(
        profile: &'static str,
        format: Option<ThinkingFormat>,
        errors: Vec<(u16, Value)>,
    ) -> Self {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let store = Arc::new(errors);
        let path = if profile == "openai-responses" {
            "/v1/responses"
        } else {
            "/v1/chat/completions"
        };
        let handler = move |Json(body): Json<Value>| {
            let mut seen = captured.lock().unwrap();
            let error = store.get(seen.len()).cloned();
            seen.push(body);
            async move {
                if let Some((status, body)) = error {
                    return (http::StatusCode::from_u16(status).unwrap(), Json(body))
                        .into_response();
                }
                if profile == "openai-responses" {
                    return Json(json!({
                        "id":"response-hello","model":"hy4","status":"completed",
                        "output":[{"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"ok"}]}],
                        "usage":{"input_tokens":6,"output_tokens":2,"total_tokens":8}
                    })).into_response();
                }
                Json(json!({
                    "choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":5,"completion_tokens":1,"total_tokens":6}
                })).into_response()
            }
        };
        let router = Router::new().route(path, post(handler));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let gateway = HttpsModelGateway::with_profile_and_http_policy(
            &format!("http://{address}/v1"),
            "fixture",
            profile,
            HttpsCodecRegistry::builtins(),
            true,
        )
        .unwrap();
        let provider = gateway
            .model("hy4".into())
            .unwrap()
            .with_model_defaults(
                ModelDefaults {
                    thinking_format: format,
                    temperature: Some(0.7),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        Self {
            requests,
            provider,
            server,
            attempts: 3,
            host_limit: None,
            logger: None,
        }
    }

    async fn before_request(
        &mut self,
        runtime: &Runtime,
        hook: impl Fn(&mut ModelRequestBeforeArgs) + Send + Sync + 'static,
    ) -> FiberHandle {
        let (bus, fiber) = super::hooks_tests::mount_hooks(&runtime.context(), move |ctx| {
            ctx.on(Listener::<ModelRequestBeforeEvent>::around(
                move |_, mut args, next| {
                    hook(&mut args);
                    Box::pin(async move { next.run(args).await })
                },
            ))
            .map_err(std::io::Error::other)?;
            Ok(())
        })
        .await;
        self.provider.hooks = Some(bus);
        fiber
    }

    async fn send(&self, preference: &str, explicit: Option<&str>) -> Vec<Chunk> {
        let mut controls = CallControls::default();
        controls.effort_value = explicit.map(|s| EffortValue(s.into()));
        controls.transport = Some(TransportPreference::NonStream);
        let call = AdapterCall {
            messages: vec![AdapterMessage {
                role: Role::User,
                content: MessageContent::Text("hello".into()),
            }],
            system: vec![],
            tools: vec![],
            metadata: Default::default(),
            purpose: CallPurpose::Primary,
            budget: None,
            task_budget: None,
            signal: Default::default(),
        };
        self.send_with(preference, controls, call).await
    }

    async fn send_with(
        &self,
        preference: &str,
        controls: CallControls,
        call: AdapterCall,
    ) -> Vec<Chunk> {
        let model = ModelRef {
            provider_id: Some("gateway".into()),
            model_id: "hy4".into(),
        };
        let adapter: Arc<dyn ModelAdapter> = if self.provider.may_probe_chat_effort() {
            // 未标明格式的网关直接使用生产适配器的默认预算。
            Arc::new(self.provider.clone())
        } else {
            Arc::new(Route(self.provider.clone(), self.attempts))
        };
        let catalog = crate::model_catalog(
            model.clone(),
            vec![ModelProviderInfo {
                id: "gateway".into(),
                name: "test".into(),
                models: vec!["hy4".into()],
                default_model: "hy4".into(),
            }],
            BTreeMap::from([(model, adapter)]),
        );
        let configs = AgentModelConfigs::default();
        let mut agent = AgentContext::default();
        agent.identity.session_id = "session".into();
        agent.presenter.model = Some(
            agent_runtime_contracts::execution_and_scheduling::ModelRef::new("gateway", "hy4"),
        );
        agent.presenter.effort = Some(AgentPresenterEffort::Name(preference.to_owned()));
        configs.start(&AgentLoopStart {
            session_id: "session".into(),
            submission_id: "input".into(),
            agent_context: agent,
        });
        configs.activate(&"session".into(), &"input".into(), &"run".into());
        let mut context = CallContext::new(
            "req".into(),
            "run".into(),
            Instant::now() + Duration::from_secs(8),
            "test".into(),
        );
        context.session_id = Some("session".into());
        if let Some(limit) = self.host_limit {
            context.set_model_max_attempts(limit);
        }
        let runtime = ScopedModelRuntime::for_catalog(
            &catalog,
            None,
            None,
            context.clone(),
            CodecRegistry::https_builtins(),
        )
        .with_agent_models(&configs)
        .with_request_log(self.logger.clone());
        let prepared = SessionModelFallback::Initial
            .scope(
                &context,
                runtime.prepare_call(
                    Some(PrepareCallOptions {
                        target: None,
                        controls: Some(controls),
                    }),
                    None,
                ),
            )
            .await
            .unwrap();
        prepared.stream(call).collect().await
    }
}

fn reason(chunks: &[Chunk]) -> Option<&str> {
    chunks.iter().find_map(|chunk| match chunk {
        Chunk::Extension { kind, payload, .. } if kind == "control.degraded" => {
            payload["reason"].as_str()
        }
        _ => None,
    })
}
fn success(chunks: &[Chunk]) {
    assert!(
        matches!(chunks.last(), Some(Chunk::Finish(Ok(_)))),
        "{chunks:?}"
    );
}
fn refused(code: &str) -> Value {
    json!({"error":{"code":code,"param":"reasoning_effort","message":"test"}})
}

#[tokio::test]
async fn unknown_chat_tries_the_requested_level_without_relaxing_explicit_controls() {
    let fixture = Fixture::new(None, vec![]).await;
    let chunks = fixture.send("high", None).await;
    success(&chunks);
    assert_eq!(reason(&chunks), None);
    success(&fixture.send("low", None).await);
    let strict = fixture.send("high", Some("high")).await;
    assert!(matches!(strict.last(), Some(Chunk::Finish(Err(_)))));
    let seen = fixture.requests.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0]["reasoning_effort"], "high");
    assert_eq!(seen[1]["reasoning_effort"], "low");
    for body in seen.iter() {
        for field in ["enable_thinking", "thinking", "reasoning", "temperature"] {
            assert!(body.get(field).is_none());
        }
    }
}

#[tokio::test]
async fn unknown_chat_rejection_restores_sampling_then_skips_the_rejected_parameter() {
    let fixture = Fixture::new(None, vec![(400, refused("unsupported_parameter"))]).await;
    let first = fixture.send("high", None).await;
    success(&first);
    assert_eq!(reason(&first), Some("provider_rejected_parameter"));
    let next = fixture.send("low", None).await;
    success(&next);
    assert_eq!(reason(&next), Some("cached_unsupported_parameter"));
    let seen = fixture.requests.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0]["reasoning_effort"], "high");
    assert!(seen[0].get("temperature").is_none());
    assert_eq!(seen[0]["model"], seen[1]["model"]);
    assert_eq!(seen[0]["messages"], seen[1]["messages"]);
    assert_eq!(seen[1]["temperature"], 0.7);
    assert_eq!(seen[1], seen[2]);
    for key in ["reasoning_effort", "enable_thinking", "thinking"] {
        assert!(seen[1].get(key).is_none());
    }
}

#[tokio::test]
async fn read_only_hook_preserves_effort_fallback_and_rejection_scope() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    for (status, code, next_effort) in [
        (400, "unsupported_parameter", None),
        (422, "invalid_value", Some("low")),
    ] {
        let mut fixture = Fixture::new(None, vec![(status, refused(code))]).await;
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let observed = attempts.clone();
        let _fiber = fixture
            .before_request(&runtime, move |args| {
                observed.lock().unwrap().push(args.attempt);
            })
            .await;
        let first = fixture.send("high", None).await;
        success(&first);
        assert_eq!(reason(&first), Some("provider_rejected_parameter"));
        let cached = fixture.send("high", None).await;
        success(&cached);
        assert_eq!(reason(&cached), Some("cached_unsupported_parameter"));
        success(&fixture.send("low", None).await);
        assert_eq!(*attempts.lock().unwrap(), [1, 2, 1, 1]);
        let seen = fixture.requests.lock().unwrap();
        assert_eq!(seen.len(), 4);
        assert_eq!(seen[0]["reasoning_effort"], "high");
        assert_eq!(seen[0]["messages"], seen[1]["messages"]);
        assert!(seen[1].get("reasoning_effort").is_none());
        assert_eq!(seen[1], seen[2]);
        assert_eq!(
            seen[3].get("reasoning_effort").and_then(Value::as_str),
            next_effort
        );
    }
}

#[tokio::test]
async fn rewritten_hook_requests_neither_retry_nor_cache_agent_effort_rejections() {
    for structured in [true, false] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let mut fixture = Fixture::new(None, vec![(400, refused("unsupported_parameter"))]).await;
        let _fiber = fixture
            .before_request(&runtime, move |args| {
                if structured {
                    args.call.as_mut().unwrap().messages[0].content =
                        MessageContent::Text("changed".into());
                } else {
                    let mut body: Value = serde_json::from_slice(&args.request.body).unwrap();
                    body["messages"][0]["content"] = json!("changed");
                    args.request.body = serde_json::to_vec(&body).unwrap();
                }
            })
            .await;
        let first = fixture.send("high", None).await;
        assert!(matches!(first.last(), Some(Chunk::Finish(Err(_)))));
        fixture.provider.hooks = None;
        success(&fixture.send("high", None).await);
        let seen = fixture.requests.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0]["messages"][0]["content"], "changed");
        assert_eq!(seen[1]["messages"][0]["content"], "hello");
        assert!(seen.iter().all(|body| body["reasoning_effort"] == "high"));
    }
}

#[tokio::test]
async fn unknown_chat_rejecting_high_does_not_disable_low_or_exceed_a_host_limit() {
    let mut fixture = Fixture::new(None, vec![(422, refused("invalid_value"))]).await;
    fixture.host_limit = Some(NonZeroU32::MIN);
    let first = fixture.send("high", None).await;
    assert!(matches!(first.last(), Some(Chunk::Finish(Err(_)))));
    assert_eq!(fixture.requests.lock().unwrap().len(), 1);
    success(&fixture.send("low", None).await);
    success(&fixture.send("high", None).await);
    let seen = fixture.requests.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[1]["reasoning_effort"], "low");
    assert!(seen[2].get("reasoning_effort").is_none());
}

#[tokio::test]
async fn generic_errors_do_not_disable_probing_or_trigger_compatibility_retries() {
    let fixture = Fixture::new(
        None,
        vec![(400, json!({"error":{"message":"bad reasoning_effort"}}))],
    )
    .await;
    let first = fixture.send("high", None).await;
    assert!(matches!(first.last(), Some(Chunk::Finish(Err(_)))));
    success(&fixture.send("high", None).await);
    let seen = fixture.requests.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|body| body["reasoning_effort"] == "high"));
}

#[tokio::test]
async fn toggle_and_known_formats_send_only_their_own_fields() {
    for format in [
        ThinkingFormat::Qwen,
        ThinkingFormat::OpenAi,
        ThinkingFormat::DeepSeek,
    ] {
        let fixture = Fixture::new(Some(format), vec![]).await;
        let chunks = fixture.send("high", None).await;
        success(&chunks);
        let seen = fixture.requests.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let body = &seen[0];
        if format == ThinkingFormat::Qwen {
            assert_eq!(reason(&chunks), Some("effort_to_toggle"));
            assert_eq!(body["enable_thinking"], true);
            assert!(body.get("reasoning_effort").is_none());
        } else {
            assert_eq!(reason(&chunks), None);
            assert_eq!(body["reasoning_effort"], "high");
            assert!(body.get("enable_thinking").is_none());
        }
        assert_eq!(
            body.get("thinking").is_some(),
            format == ThinkingFormat::DeepSeek
        );
    }
}

#[tokio::test]
async fn parameter_rejection_reencodes_once_and_remembers_only_the_agent_preference() {
    let fixture = Fixture::new(
        Some(ThinkingFormat::OpenAi),
        vec![(400, refused("unsupported_parameter"))],
    )
    .await;
    let first = fixture.send("high", None).await;
    success(&first);
    assert_eq!(reason(&first), Some("provider_rejected_parameter"));
    let next = fixture.send("low", None).await;
    success(&next);
    assert_eq!(reason(&next), Some("cached_unsupported_parameter"));
    success(&fixture.send("high", Some("low")).await);
    let seen = fixture.requests.lock().unwrap();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0]["reasoning_effort"], "high");
    assert!(seen[0].get("temperature").is_none());
    assert_eq!(seen[1]["temperature"], 0.7);
    assert_eq!(seen[1]["messages"], seen[0]["messages"]);
    assert_eq!(seen[1]["model"], seen[0]["model"]);
    assert!(seen[1].get("reasoning_effort").is_none());
    assert_eq!(seen[1], seen[2]);
    assert_eq!(seen[3]["reasoning_effort"], "low");
}

#[tokio::test]
async fn invalid_value_does_not_disable_other_levels_or_extend_the_attempt_budget() {
    let mut fixture = Fixture::new(
        Some(ThinkingFormat::OpenAi),
        vec![(422, refused("invalid_value"))],
    )
    .await;
    fixture.attempts = 1;
    let first = fixture.send("high", None).await;
    assert!(matches!(first.last(), Some(Chunk::Finish(Err(_)))));
    assert_eq!(fixture.requests.lock().unwrap().len(), 1);
    success(&fixture.send("low", None).await);
    let high = fixture.send("high", None).await;
    success(&high);
    assert_eq!(reason(&high), Some("cached_unsupported_parameter"));
    assert_eq!(
        fixture.requests.lock().unwrap()[1]["reasoning_effort"],
        "low"
    );
}

#[tokio::test]
async fn never_replay_generic_errors_or_retry_a_rejected_fallback() {
    for (status, body) in [
        (400, json!({"error":{"message":"reasoning_effort"}})),
        (
            422,
            json!({"error":{"code":"invalid_value","param":"temperature"}}),
        ),
        (401, refused("unsupported_parameter")),
        (403, refused("unsupported_parameter")),
        (429, refused("unsupported_parameter")),
        (500, refused("unsupported_parameter")),
    ] {
        let fixture = Fixture::new(Some(ThinkingFormat::OpenAi), vec![(status, body)]).await;
        let chunks = fixture.send("high", None).await;
        assert!(matches!(chunks.last(), Some(Chunk::Finish(Err(_)))));
        assert_eq!(fixture.requests.lock().unwrap().len(), 1);
        assert_eq!(reason(&chunks), None);
    }
    let fixture = Fixture::new(
        Some(ThinkingFormat::OpenAi),
        vec![(400, refused("unsupported_parameter")); 2],
    )
    .await;
    let chunks = fixture.send("high", None).await;
    assert!(matches!(chunks.last(), Some(Chunk::Finish(Err(_)))));
    assert_eq!(fixture.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn responses_retries_only_the_specific_effort_field_and_restores_sampling() {
    let error = json!({"error":{"param":"reasoning.effort","code":"unsupported_parameter"}});
    let fixture = Fixture::gateway("openai-responses", None, vec![(422, error)]).await;
    let chunks = fixture.send("high", None).await;
    success(&chunks);
    assert_eq!(reason(&chunks), Some("provider_rejected_parameter"));
    let seen = fixture.requests.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0]["reasoning"]["effort"], "high");
    assert!(seen[1].get("reasoning").is_none());
    assert_eq!(seen[1]["temperature"], 0.7);
}

#[tokio::test]
async fn only_lower_declared_levels_and_preserve_explicit_effort() {
    let mut fixture = Fixture::new(Some(ThinkingFormat::OpenAi), vec![]).await;
    let directory = reasoning::DiscoveredLevels::default();
    let list = parse_model_list(
        br#"{"data":[
            {"id":"other","supported_protocols":["responses"],"supported_reasoning_efforts":["high"]},
            {"id":"hy4","supported_protocols":["chat"],"supported_reasoning_efforts":["medium","high"]},
            {"id":"hy4","supported_reasoning_efforts":["max"]}
        ]}"#,
        Some(HttpsModelProtocol::OpenAiChat),
        &[],
    )
    .unwrap();
    assert_eq!(list.data.len(), 1);
    assert_eq!(list.data[0].id, "hy4");
    directory.refresh(&list.data);
    fixture.provider.reasoning = Arc::new(directory.for_model("hy4"));
    let max = fixture.send("max", None).await;
    success(&max);
    assert_eq!(reason(&max), Some("unsupported_effort_level"));
    success(&fixture.send("low", None).await);
    success(&fixture.send("3", None).await);
    success(&fixture.send("low", Some("xhigh")).await);
    let seen = fixture.requests.lock().unwrap();
    assert_eq!(seen[0]["reasoning_effort"], "high");
    assert!(seen[1].get("reasoning_effort").is_none());
    assert!(seen[2].get("reasoning_effort").is_none());
    assert_eq!(seen[3]["reasoning_effort"], "xhigh");
}

#[tokio::test]
async fn rejection_does_not_poison_a_new_adapter_or_an_explicit_request() {
    let mut fixture = Fixture::new(
        Some(ThinkingFormat::OpenAi),
        vec![(400, refused("unsupported_parameter")); 2],
    )
    .await;
    let strict = fixture.send("high", Some("high")).await;
    assert!(matches!(strict.last(), Some(Chunk::Finish(Err(_)))));
    success(&fixture.send("high", None).await);
    fixture.provider.reasoning = Arc::default();
    success(&fixture.send("high", None).await);
    let seen = fixture.requests.lock().unwrap();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[1]["reasoning_effort"], "high");
    assert_eq!(seen[3]["reasoning_effort"], "high");
}

#[tokio::test]
async fn rejection_expires_on_refresh_and_after_thirty_minutes() {
    let mut fixture = Fixture::new(
        Some(ThinkingFormat::OpenAi),
        vec![(400, refused("unsupported_parameter")); 2],
    )
    .await;
    fixture.attempts = 1;
    let directory = reasoning::DiscoveredLevels::default();
    fixture.provider.reasoning = Arc::new(directory.for_model("hy4"));
    for _ in 0..2 {
        let failed = fixture.send("high", None).await;
        assert!(matches!(failed.last(), Some(Chunk::Finish(Err(_)))));
        directory.refresh(&[]);
    }
    let mut fresh = Fixture::new(
        Some(ThinkingFormat::OpenAi),
        vec![(400, refused("unsupported_parameter"))],
    )
    .await;
    fresh.attempts = 1;
    let _ = fresh.send("high", None).await;
    let cached = fresh.send("high", None).await;
    assert_eq!(reason(&cached), Some("cached_unsupported_parameter"));
    // 仅推进缓存时钟。HTTP 的 std::time 截止时间不能与虚拟时钟混用。
    let context = CallContext::new(
        "req".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(8),
        "test".into(),
    );
    let model = ModelRef {
        provider_id: Some("gateway".into()),
        model_id: "hy4".into(),
    };
    let agent = crate::reasoning_policy::AgentPreference::apply(
        &context,
        &model,
        None,
        &mut CallControls::default(),
        None,
        EffortValue("high".into()),
    );
    assert_eq!(
        fresh.provider.agent_attempt(&agent).1.reasoning_effort,
        None
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(1801)).await;
    assert_eq!(
        fresh
            .provider
            .agent_attempt(&agent)
            .1
            .reasoning_effort
            .as_deref(),
        Some("high")
    );
}

#[tokio::test]
async fn request_log_separates_requested_and_effective_controls_on_each_attempt() {
    use crate::request_log::{recording, writer::Queue};
    use std::io::Read;
    let mut fixture = Fixture::new(
        Some(ThinkingFormat::OpenAi),
        vec![(400, refused("unsupported_parameter"))],
    )
    .await;
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("llm");
    let session = home.path().to_owned();
    let (queue, writer) = Queue::start(move |_| Some(session.clone())).unwrap();
    let sink = queue.clone();
    let logger = Arc::new(RequestLog::new(move |info| {
        Some(recording::wrap(info, dir.clone(), sink.clone()))
    }));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    let _fiber = host
        .inject("test.reasoning-log", InjectSpec::none(), move |ctx| {
            let logger = logger.clone();
            async move {
                ctx.provide(logger)?;
                Ok::<_, cordis_plugin_sdk::ResourceError>(())
            }
        })
        .await
        .unwrap();
    fixture.logger = Some(host.get::<RequestLog>().unwrap());
    success(&fixture.send("high", None).await);
    queue.close();
    writer.join().unwrap();
    let mut text = String::new();
    let file = std::fs::File::open(home.path().join("llm/requests.jsonl.gz")).unwrap();
    flate2::read::MultiGzDecoder::new(file)
        .read_to_string(&mut text)
        .unwrap();
    let rows = text
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["params"]["agent_effort"]["requested"], "high");
    assert_eq!(rows[0]["params"]["output_config"]["effort"], "high");
    assert_eq!(rows[1]["httpStatus"], 400);
    assert!(rows[1]["errorBody"].is_null());
    assert_eq!(rows[2]["attemptNumber"], 2);
    assert_eq!(rows[0]["requestId"], rows[2]["requestId"]);
    assert!(rows[2].to_string().contains("provider_rejected_parameter"));
}

#[tokio::test]
async fn effort_fallback_spends_a_retry_before_rate_limiting() {
    use crate::reasoning_policy::{AgentPreference, scope_stream};
    use agent_model_inference_support::RetryBudget;
    for retries in [0, 1, 2] {
        let fixture = Fixture::new(
            None,
            vec![
                (400, refused("unsupported_parameter")),
                (429, json!({"error":{"message":"busy"}})),
            ],
        )
        .await;
        let mut context = CallContext::new(
            "req".into(),
            "run".into(),
            Instant::now() + Duration::from_secs(8),
            "test".into(),
        );
        context.set_model_max_attempts(NonZeroU32::new(3).unwrap());
        context.set_model_route_check(|| true);
        let agent = AgentPreference::apply(
            &context,
            &ModelRef {
                provider_id: None,
                model_id: "hy4".into(),
            },
            None,
            &mut CallControls::default(),
            None,
            EffortValue("high".into()),
        );
        let budget = RetryBudget::new(retries);
        let source = budget.open(|| {
            fixture
                .provider
                .stream_structured(super::hooks_tests::structured_call(), context, 64)
                .unwrap()
        });
        let chunks: Vec<_> = scope_stream(Some(agent), source).collect().await;
        let Some(Chunk::Finish(Err(failure))) = chunks.last() else {
            panic!("expected failure")
        };
        let seen = fixture.requests.lock().unwrap();
        assert_eq!(seen[0]["reasoning_effort"], "high");
        if retries == 0 {
            assert_eq!(seen.len(), 1);
            assert_eq!(failure.status_code, Some(400));
        } else {
            assert_eq!(seen.len(), 2);
            assert!(seen[1].get("reasoning_effort").is_none());
            assert_eq!(failure.status_code, Some(429));
        }
        assert_eq!(budget.remaining(), retries.saturating_sub(1));
        assert_eq!(budget.can_replay(), retries == 2);
    }
}
