use super::*;
use crate::{
    persistence::{TurnLifecyclePlugin, TurnLifecycleService},
    tests::sse_bus_support as sse,
};
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};
use core_contracts::{
    ModelAdapter, ModelChunk, ModelChunkStream, ModelFailure, ModelFailureDetail,
    ModelProviderInfo, ModelRef, TurnLifecycleStore,
};
use futures_util::stream;
use model_access_contracts::services::LlmRuntime;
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
            .reflect()
            .get::<TurnLifecycleService>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );
    let _bus = sse::mount(&mut state).await;

    let current = store.read_events(SESSION, 0, 100).unwrap();
    let after = current.last().unwrap().sequence;
    let event_path = format!("/api/v1/event?session_id={SESSION}");
    let mut stream = sse::open(&router(state.clone()), &event_path, None, None).await;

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
    let (cursor, frame) = sse::next_event(&mut stream, "task.failed").await;
    assert!(
        cursor.is_none(),
        "real-time SSE notifications do not carry replay cursors"
    );
    let fact = &frame["properties"];
    assert_eq!(fact["eventID"], failed.event_id);
    assert_eq!(fact["eventType"], "TurnFailed");
    assert_eq!(fact["eventVersion"], 1);
    assert_eq!(fact["payload"], payload);
}
