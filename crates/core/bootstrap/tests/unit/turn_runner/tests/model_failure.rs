use super::*;
use crate::persistence::{TurnLifecyclePlugin, TurnLifecycleService};
use cordis_rs::{PreparedPlugin, Runtime};
use core_contracts::{
    ModelAdapter, ModelChunk, ModelChunkStream, ModelFailure, ModelFailureDetail,
    ModelProviderInfo, ModelRef, TurnLifecycleStore,
};
use core_services::base::LlmRuntime;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::sync::Arc;

struct BrokenResponse;

impl ModelAdapter for BrokenResponse {
    fn stream<'a>(&'a self, _: KernelModelRequest<'a>, _: CallContext) -> ModelChunkStream<'a> {
        Box::pin(stream::iter([ModelChunk::Finish(Err(
            ModelFailure::from_detail(ModelFailureDetail::Protocol).with_upstream_status(200),
        ))]))
    }
}

#[tokio::test]
async fn model_failure_commits_sanitized_error_and_streams_the_same_fact() {
    let mut state = setup(&["malformed provider response", "waiting"]).await;
    let store = state.storage.as_ref().unwrap().clone();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context_handle = runtime.context();
    let backend: Arc<dyn TurnLifecycleStore> = Arc::new(store.clone());
    let lifecycle = PreparedPlugin::prepare(TurnLifecyclePlugin, backend).unwrap();
    let _fiber = context_handle.spawn(lifecycle).await.unwrap();
    state.bind_turn_lifecycle(
        context_handle
            .lookup_service::<TurnLifecycleService>()
            .unwrap(),
    );

    let current = store.read_events(SESSION, 0, 100).unwrap();
    let after = current.last().unwrap().sequence;
    let subscription = Request::builder()
        .uri(format!("/api/v1/sessions/{SESSION}/events/stream"))
        .header("last-event-id", format!("{SESSION}:{after}"))
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(subscription).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut sse = response.into_body().into_data_stream();

    let model = ModelRef {
        provider_id: "fixture".into(),
        model_id: "model".into(),
    };
    let models = LlmRuntime::new(
        model.clone(),
        vec![ModelProviderInfo {
            id: model.provider_id.clone(),
            name: model.provider_id.clone(),
            models: vec![model.model_id.clone()],
            default_model: model.model_id.clone(),
        }],
        [(
            model.clone(),
            Arc::new(BrokenResponse) as Arc<dyn ModelAdapter>,
        )]
        .into(),
    );
    let provider = models.resolve(&model).unwrap();
    let gate = TextGate::default();
    let failure = TurnRunner::new(&provider, &gate)
        .run_active(&state, &FIRST.into(), context())
        .await
        .unwrap_err();
    let TurnRunnerError::Kernel(failure) = failure else {
        panic!("expected a kernel model failure");
    };
    assert_eq!(failure.category, ErrorCategory::Validation);
    let normalized = json!({
        "code": "protocol",
        "status": 200,
        "message": "模型响应不符合协议"
    });
    assert_eq!(
        serde_json::to_value(failure.model_error()).unwrap(),
        normalized
    );

    let events = store.read_events(SESSION, after, 100).unwrap();
    let [failed, started] = events.as_slice() else {
        panic!("expected the Failed fact and promotion together: {events:?}");
    };
    assert_eq!(failed.event_type, "TurnFailed");
    assert_eq!(failed.event_version, 1);
    assert_eq!(started.event_type, "TurnStarted");
    assert_eq!(started.turn_id.as_deref(), Some(SECOND));
    let payload = json!({
        "turn_id": FIRST,
        "state": "Failed",
        "state_version": 3,
        "model_error": normalized
    });
    assert_eq!(
        serde_json::from_str::<Value>(failed.payload_json.as_deref().unwrap()).unwrap(),
        payload
    );
    let frame = tokio::time::timeout(Duration::from_secs(2), sse.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = std::str::from_utf8(&frame).unwrap();
    assert!(
        text.lines().any(|line| line == "event: TurnFailed"),
        "{text}"
    );
    let data = text
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap();
    let fact: Value = serde_json::from_str(data).unwrap();
    assert_eq!(fact["event_version"], 1);
    assert_eq!(
        serde_json::from_str::<Value>(fact["payload_json"].as_str().unwrap()).unwrap(),
        payload
    );
}
