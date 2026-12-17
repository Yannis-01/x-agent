//! PR-1 ModelPort 适配验证：零出站准备、一次性分发、before_send 收口、
//! 物理 attempt 唯一性、凭据隔离、能力/错误映射与曝光证据。
//! 脚本模型经与真实传输相同的 WireSendGate 受理入口模拟物理发送。

mod support;

use agent_runtime_contracts::agent_kernel::{
    ContinuationCapability, ContinuationToken, ModelCapabilityQuery, ModelChunk, ModelFinish,
    ModelPort, PreparedModelCall, RetrySafety,
};
use codeagent_plugin_cac_llm::model_port::{AdapterOptions, ExposureCategory, ModelPortAdapter};
use core_contracts::CancellationToken;
use core_contracts::agent_kernel::{KernelErrorCode, ModelBlock, RunId};
use futures_util::StreamExt;
use std::sync::Arc;
use support::model_port::{self as mock, MockBinder, MockRuntime, ObserverMode, RecordingObserver};

fn adapter(
    attempts: Vec<Vec<model_access_contracts::inference::Chunk>>,
    mode: ObserverMode,
) -> (
    Arc<mock::MockState>,
    ModelPortAdapter,
    Arc<RecordingObserver>,
) {
    let (state, runtime) = MockRuntime::new(attempts);
    let binder = Arc::new(MockBinder {
        runtime: Arc::new(runtime),
        bind_error: None,
    });
    let observer = RecordingObserver::new(mode);
    (
        state,
        ModelPortAdapter::new(binder, AdapterOptions::default()),
        observer,
    )
}

#[tokio::test]
async fn sdv_prepare_freezes_without_outbound() {
    let (state, adapter, observer) =
        adapter(vec![mock::success_chunks("ok")], ObserverMode::Accept);
    let request = mock::prepare_request("turn-1", "run-1");
    let prepared = adapter
        .prepare_observed(request.clone(), observer.clone())
        .await
        .unwrap();
    assert_eq!(state.prepares.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(observer.requests().is_empty());
    assert!(prepared.dispatch_receipts().is_empty());
    let descriptor = prepared.descriptor();
    assert_eq!(descriptor.model_request_id, request.model_request_id);
    assert_eq!(descriptor.attempt_id, request.attempt_id);
    assert_eq!(descriptor.binding_digest, request.binding_digest);
    descriptor.request_digest.validate().unwrap();
    assert_eq!(
        prepared.exposure_evidence().category,
        ExposureCategory::NotExposed
    );
}

#[tokio::test]
async fn sdv_prepare_binds_structured_payload_to_model_request() {
    use core_contracts::agent_kernel::ModelContent;
    use serde_json::json;

    let (state, adapter, observer) = adapter(Vec::new(), ObserverMode::Accept);
    for (kind, first, second) in [
        (
            "image",
            json!({"type":"image","source":{"url":"https://example.invalid/first.png"}}),
            json!({"type":"image","source":{"url":"https://example.invalid/second.png"}}),
        ),
        (
            "tool_result",
            json!({"type":"tool_result","tool_use_id":"call-1","content":"first result"}),
            json!({"type":"tool_result","tool_use_id":"call-1","content":"second result"}),
        ),
    ] {
        let request = |payload| {
            let mut request = mock::prepare_request("turn-1", "run-1");
            request.context.messages[0].content = vec![ModelBlock::Content(ModelContent {
                kind: kind.into(),
                text: None,
                payload,
            })];
            request
        };
        let left = adapter
            .prepare_observed(request(first.clone()), observer.clone())
            .await
            .unwrap();
        let same = adapter
            .prepare_observed(request(first), observer.clone())
            .await
            .unwrap();
        let right = adapter
            .prepare_observed(request(second), observer.clone())
            .await
            .unwrap();

        assert_eq!(
            left.descriptor().request_digest,
            same.descriptor().request_digest
        );
        assert_ne!(
            left.descriptor().request_digest,
            right.descriptor().request_digest
        );
    }
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sdv_visible_tools_are_bound_and_sent_to_the_model() {
    use core_contracts::structured_model::ToolSchema;
    let request = mock::prepare_request("turn-1", "run-1");
    let (_, empty, observer) = adapter(Vec::new(), ObserverMode::Accept);
    let baseline = empty
        .prepare_observed(request.clone(), observer.clone())
        .await
        .unwrap();
    let (state, port, _) = adapter(vec![mock::success_chunks("ok")], ObserverMode::Accept);
    use codeagent_plugin_cac_llm::model_port::adapter::ModelInputs;
    let port = port.with_inputs(Arc::new(|_| {
        Box::pin(async {
            Ok(ModelInputs {
                tools: vec![ToolSchema {
                    name: "Agent".into(),
                    description: Some("Dispatch a child".into()),
                    input_schema: serde_json::json!({"type":"object"}),
                    cache_control: None,
                    allowed_callers: None,
                    defer_loading: None,
                    eager_input_streaming: None,
                    strict: None,
                }],
                ..Default::default()
            })
        })
    }));
    let prepared = port.prepare_observed(request, observer).await.unwrap();
    assert_ne!(
        baseline.descriptor().request_digest,
        prepared.descriptor().request_digest
    );
    prepared.complete(CancellationToken::new()).await.unwrap();
    assert_eq!(state.sent_tools.lock().unwrap().as_slice(), &["Agent"]);
}

#[tokio::test]
async fn sdv_complete_maps_reply_and_observes_once() {
    let (state, adapter, observer) = adapter(
        vec![mock::success_chunks("final text")],
        ObserverMode::Accept,
    );
    let request = mock::prepare_request("turn-1", "run-2");
    let prepared = adapter
        .prepare_observed(request.clone(), observer.clone())
        .await
        .unwrap();
    let reply = prepared.complete(CancellationToken::new()).await.unwrap();
    assert_eq!(reply.model_request_id, request.model_request_id);
    assert_eq!(reply.attempt_id, request.attempt_id);
    assert_eq!(reply.content, vec![ModelBlock::Text("final text".into())]);
    assert!(reply.tool_calls.is_empty());
    assert_eq!(reply.usage.input_tokens, mock::USAGE.input_tokens);
    assert_eq!(reply.usage.output_tokens, mock::USAGE.output_tokens);
    assert_eq!(
        reply.usage.total_tokens,
        mock::USAGE.input_tokens + mock::USAGE.output_tokens
    );
    assert_eq!(reply.finish, ModelFinish::Stop);
    assert!(reply.continuation.is_none());
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 1);
    let requests = observer.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].descriptor.attempt_id, request.attempt_id);
    requests[0].request_digest.validate().unwrap();
    let receipts = prepared.dispatch_receipts();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].request_digest, requests[0].request_digest);
    assert_eq!(
        receipts[0].dispatch.dispatch_kind,
        agent_runtime_contracts::agent_kernel::ModelDispatchKind::Complete
    );
    assert!(prepared.exposure_evidence().trusted_usage);
}

#[tokio::test]
async fn sdv_stream_normalizes_and_tracks_exposure() {
    let (_state, adapter, observer) =
        adapter(vec![mock::success_chunks("streamed")], ObserverMode::Accept);
    let request = mock::prepare_request("turn-1", "run-3");
    let prepared = adapter
        .prepare_observed(request.clone(), observer.clone())
        .await
        .unwrap();
    let mut stream = prepared.stream(CancellationToken::new());
    let mut deltas = Vec::new();
    let mut blocks = Vec::new();
    let mut finish = None;
    while let Some(item) = stream.next().await {
        match item.unwrap() {
            ModelChunk::Delta(delta) => deltas.push(delta),
            ModelChunk::BlockCompleted(block) => blocks.push(block),
            ModelChunk::Finish(reply) => finish = Some(reply),
        }
    }
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].run_id, request.run_id);
    assert_eq!(deltas[0].attempt_id, request.attempt_id);
    assert_eq!(deltas[0].segment_seq, 1);
    assert_eq!(
        deltas[0].kind,
        agent_runtime_contracts::agent_kernel::DeltaKind::Text
    );
    assert_eq!(blocks, vec![ModelBlock::Text("streamed".into())]);
    let reply = finish.unwrap();
    assert_eq!(reply.content, vec![ModelBlock::Text("streamed".into())]);
    assert_eq!(reply.attempt_id, request.attempt_id);
    let evidence = prepared.exposure_evidence();
    assert_eq!(evidence.category, ExposureCategory::BodyExposed);
    assert!(evidence.visible_chunks >= 1);
    assert_eq!(evidence.send_count, 1);
}

#[tokio::test]
async fn sdv_second_dispatch_returns_call_already_dispatched() {
    let (state, adapter, observer) =
        adapter(vec![mock::success_chunks("once")], ObserverMode::Accept);
    let prepared = adapter
        .prepare_observed(mock::prepare_request("turn-1", "run-4"), observer.clone())
        .await
        .unwrap();
    prepared.complete(CancellationToken::new()).await.unwrap();
    let error = prepared
        .complete(CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::CallAlreadyDispatched);
    let mut stream = prepared.stream(CancellationToken::new());
    let first = stream.next().await.unwrap().unwrap_err();
    assert_eq!(first.code, KernelErrorCode::CallAlreadyDispatched);
    assert!(stream.next().await.is_none());
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(observer.requests().len(), 1);
}

#[tokio::test]
async fn sdv_physical_retry_allocates_unique_attempt_ids() {
    let (state, adapter, observer) = adapter(
        vec![
            mock::retryable_failure_chunks(),
            mock::success_chunks("retried"),
        ],
        ObserverMode::Accept,
    );
    let request = mock::prepare_request("turn-1", "run-5");
    let prepared = adapter
        .prepare_observed(request.clone(), observer.clone())
        .await
        .unwrap();
    let reply = prepared.complete(CancellationToken::new()).await.unwrap();
    assert_eq!(reply.content, vec![ModelBlock::Text("retried".into())]);
    // 逻辑分发标识不变；每次物理发送的 attempt 唯一。
    assert_eq!(reply.attempt_id, request.attempt_id);
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 2);
    let requests = observer.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].descriptor.attempt_id, request.attempt_id);
    assert_ne!(
        requests[1].descriptor.attempt_id,
        requests[0].descriptor.attempt_id
    );
    assert_eq!(
        requests[0].descriptor.model_request_id,
        requests[1].descriptor.model_request_id
    );
    let receipts = prepared.dispatch_receipts();
    assert_eq!(receipts.len(), 2);
    assert_ne!(receipts[0].attempt_id, receipts[1].attempt_id);
    assert_eq!(prepared.exposure_evidence().send_count, 2);
}

#[tokio::test]
async fn sdv_digest_mismatch_after_observation_blocks_send() {
    let (state, adapter, observer) = adapter(
        vec![mock::success_chunks("never sent")],
        ObserverMode::RejectDigest,
    );
    let prepared = adapter
        .prepare_observed(mock::prepare_request("turn-1", "run-6"), observer.clone())
        .await
        .unwrap();
    let error = prepared
        .complete(CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ModelRequestChanged);
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(observer.requests().len(), 1);
    assert!(prepared.dispatch_receipts().is_empty());
}

#[tokio::test]
async fn sdv_forged_attempt_acceptance_blocks_send() {
    let (state, adapter, observer) = adapter(
        vec![mock::success_chunks("never sent")],
        ObserverMode::RejectAttempt,
    );
    let prepared = adapter
        .prepare_observed(mock::prepare_request("turn-1", "run-7"), observer.clone())
        .await
        .unwrap();
    let error = prepared
        .complete(CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ModelRequestChanged);
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sdv_observer_failure_blocks_send() {
    let (state, adapter, observer) =
        adapter(vec![mock::success_chunks("never sent")], ObserverMode::Fail);
    let prepared = adapter
        .prepare_observed(mock::prepare_request("turn-1", "run-8"), observer.clone())
        .await
        .unwrap();
    let error = prepared
        .complete(CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::AuditUnavailable);
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sdv_model_drift_blocks_send() {
    let (state, adapter, observer) = adapter(
        vec![mock::success_chunks("never sent")],
        ObserverMode::Accept,
    );
    *state.wire_model.lock().unwrap() = "other-model".to_owned();
    let prepared = adapter
        .prepare_observed(mock::prepare_request("turn-1", "run-9"), observer.clone())
        .await
        .unwrap();
    let error = prepared
        .complete(CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ModelRequestChanged);
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(observer.requests().is_empty());
}

#[tokio::test]
async fn sdv_continuation_request_rejected_without_outbound() {
    let (state, adapter, observer) =
        adapter(vec![mock::success_chunks("ok")], ObserverMode::Accept);
    let mut request = mock::prepare_request("turn-1", "run-10");
    request.continuation = Some(ContinuationToken {
        token: "server-token".into(),
        model_request_id: request.model_request_id.clone(),
        request_digest: mock::hex_digest(),
    });
    let error = adapter
        .prepare_observed(request, observer.clone())
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::Unavailable);
    assert_eq!(state.prepares.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sdv_barrier_mismatch_rejected() {
    let (_state, adapter, observer) =
        adapter(vec![mock::success_chunks("ok")], ObserverMode::Accept);
    let mut request = mock::prepare_request("turn-1", "run-11");
    request.barrier.run_id = RunId::new("other-run");
    let error = adapter
        .prepare_observed(request, observer.clone())
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::BarrierUnsatisfied);
}

#[tokio::test]
async fn sdv_prepare_validation_rejects_bad_schema_and_empty_context() {
    let (_state, adapter, observer) =
        adapter(vec![mock::success_chunks("ok")], ObserverMode::Accept);
    let mut request = mock::prepare_request("turn-1", "run-12");
    request.schema_version = 2;
    let error = adapter
        .prepare_observed(request.clone(), observer.clone())
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::SchemaUnsupported);
    request.schema_version = 1;
    request.context.messages.clear();
    let error = adapter
        .prepare_observed(request, observer.clone())
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::InvalidInput);
}

#[tokio::test]
async fn sdv_capabilities_declare_real_continuation_and_retry_safety() {
    let (_state, adapter, _observer) =
        adapter(vec![mock::success_chunks("ok")], ObserverMode::Accept);
    let capabilities = adapter
        .capabilities(ModelCapabilityQuery {
            binding: mock::binding(),
        })
        .await
        .unwrap();
    assert_eq!(capabilities.context_window, 8192);
    assert_eq!(capabilities.max_input_tokens, Some(6000));
    assert_eq!(capabilities.max_output_tokens, Some(2048));
    assert_eq!(
        capabilities.continuation,
        ContinuationCapability::Unsupported
    );
    assert_eq!(capabilities.retry_safety, RetrySafety::BeforeExposureOnly);
}

#[tokio::test]
async fn sdv_core_error_mapping() {
    let (state, _runtime) = MockRuntime::new(vec![mock::success_chunks("ok")]);
    let runtime = MockRuntime {
        state: state.clone(),
        prepare_error: Some(model_access_contracts::inference::CoreError::Timeout),
        window_error: Some(model_access_contracts::inference::CoreError::Unavailable {
            code: "MODEL_UNAVAILABLE",
        }),
    };
    let binder = Arc::new(MockBinder {
        runtime: Arc::new(runtime),
        bind_error: None,
    });
    let adapter = ModelPortAdapter::new(binder, AdapterOptions::default());
    let error = adapter
        .prepare_observed(
            mock::prepare_request("turn-1", "run-13"),
            RecordingObserver::new(ObserverMode::Accept),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::DeadlineExceeded);
    let error = adapter
        .capabilities(ModelCapabilityQuery {
            binding: mock::binding(),
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::Unavailable);
    // 绑定接缝错误同样映射为稳定 KernelError。
    let binder = Arc::new(MockBinder {
        runtime: Arc::new(MockRuntime {
            state,
            prepare_error: None,
            window_error: None,
        }),
        bind_error: Some(model_access_contracts::inference::CoreError::PermissionDenied),
    });
    let adapter = ModelPortAdapter::new(binder, AdapterOptions::default());
    let error = adapter
        .prepare_observed(
            mock::prepare_request("turn-1", "run-14"),
            RecordingObserver::new(ObserverMode::Accept),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::Unavailable);
}

#[tokio::test]
async fn sdv_cancelled_terminal_maps_to_cancelled() {
    use model_access_contracts::inference::{CallFailure, Chunk};
    let cancelled = vec![Chunk::Finish(Err(CallFailure::from(
        core_contracts::ErrorCategory::Cancelled,
    )))];
    let (_state, adapter, observer) = adapter(vec![cancelled], ObserverMode::Accept);
    let prepared = adapter
        .prepare_observed(mock::prepare_request("turn-1", "run-15"), observer.clone())
        .await
        .unwrap();
    let mut stream = prepared.stream(CancellationToken::new());
    let error = stream.next().await.unwrap().unwrap_err();
    assert_eq!(error.code, KernelErrorCode::Cancelled);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn sdv_pre_cancelled_dispatch_yields_cancelled_without_send() {
    let (state, adapter, observer) =
        adapter(vec![mock::success_chunks("ok")], ObserverMode::Accept);
    let prepared = adapter
        .prepare_observed(mock::prepare_request("turn-1", "run-16"), observer.clone())
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = prepared.complete(cancel).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::Cancelled);
    assert_eq!(state.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(observer.requests().is_empty());
}
