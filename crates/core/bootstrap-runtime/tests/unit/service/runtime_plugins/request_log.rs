use super::*;
use crate::{
    mock_runtime::agent_loop::TurnModelRuntime,
    model_inference::{BoundTurnRuntime, bound_loopback_provider},
};
use cac_llm_contracts::services::RequestLog;
use codeagent_plugin_model_providers::{
    LoopbackModelPlugin, LoopbackModelProvider, LoopbackModelService,
};
use context_management_contracts::session::session::CreateSessionParams;
use core_contracts::{CallContext, KernelModelRequest};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallPurpose, MessageContent, Role,
};
use serde_json::{Value, json};
use std::{
    io::Read,
    time::{Duration, Instant},
};

/// Use the scheduler's admitted provider rather than the catalog binder.
#[tokio::test]
async fn admitted_turn_is_drained_before_read_only_recovery() {
    let home = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    mount_context(&mut runtime, &mut state, home.path(), home.path())
        .await
        .unwrap();
    runtime
        .mount_service::<_, RequestLog>(codeagent_plugin_cac_llm::LlmRequestPlugin, true)
        .await
        .unwrap();
    let cwd = home.path().to_owned();
    let (id, path) = runtime
        .context()
        .get::<SessionService>()
        .unwrap()
        .call_async(move |s, _| async move {
            let session = s
                .api
                .create_session(CreateSessionParams {
                    cwd: Some(cwd),
                    ..Default::default()
                })
                .await
                .unwrap();
            let id = session.context.session_id.clone();
            let dir = s.api.get_session_data_dir(&id).unwrap();
            (id, dir.join("llm/requests.jsonl.gz"))
        })
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = LoopbackModelProvider::new(listener.local_addr().unwrap(), "bound", None).unwrap();
    let router = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|| async {
            axum::Json(json!({
                "choices": [{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}
            }))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let service = runtime
        .mount_service::<_, LoopbackModelService>(LoopbackModelPlugin, config)
        .await
        .unwrap();
    let provider = bound_loopback_provider(&service);
    let bound = BoundTurnRuntime::new(&provider, &state);
    let mut ctx = CallContext::new(
        "req".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "test".into(),
    );
    ctx.session_id = Some(id.clone());
    let request = KernelModelRequest {
        messages: &[],
        remaining_tokens: 256,
        remaining_cost_micros: 0,
    };
    let api = bound.bind(&request, ctx);
    let prepared = api.prepare_call(None, None).await.unwrap();
    prepared
        .complete(AdapterCall {
            messages: vec![AdapterMessage {
                role: Role::User,
                content: MessageContent::Text("bound input".into()),
            }],
            system: vec![],
            tools: vec![],
            metadata: Default::default(),
            purpose: CallPurpose::Primary,
            budget: None,
            task_budget: None,
            signal: Default::default(),
        })
        .await
        .unwrap();
    server.abort();
    retire(&mut runtime, &mut RuntimeMounts::default(), &mut state)
        .await
        .unwrap();
    assert!(runtime.context().get::<RequestLog>().is_err());
    let mut contents = String::new();
    flate2::read::MultiGzDecoder::new(std::fs::File::open(path).unwrap())
        .read_to_string(&mut contents)
        .unwrap();
    let row: Value = serde_json::from_str(&contents).unwrap();
    assert_eq!(row["sessionId"], id.as_str());
    assert_eq!(row["params"]["messages"][0]["content"], "bound input");
    runtime.shutdown().await.unwrap();
}
