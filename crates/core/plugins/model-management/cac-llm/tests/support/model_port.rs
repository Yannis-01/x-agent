//! 脚本模型运行时：零出站准备、可编排物理尝试、经 WireSendGate 的模拟传输。
//!
//! MockBackend 在每次物理尝试前调用与真实 HttpTransport 相同的收口
//! 受理（wire_gate::current + accept_final_send），受理通过才计数一次
//! 物理发送；可重试终态在内部消费并重开下一尝试，模拟 Provider 物理重试。
//!
//! 共享辅助按套件按需取用，允许未使用项。
#![allow(dead_code)]
#![allow(clippy::result_large_err)]

use agent_runtime_contracts::agent_kernel::{
    BeforeSendObserver, BeforeSendRequest, ObservationAccepted,
};
use codeagent_plugin_cac_llm::model_port::wire_gate;
use core_contracts::agent_kernel::{
    AttemptId, BarrierReceipt, Digest, DigestAlgorithm, KernelError, KernelErrorCode, ModelBinding,
    ModelBlock, Revision, RunId,
};
use core_contracts::{CancellationToken, ErrorCategory, ModelRef, ModelUsage, TurnId};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, CallFailure, Chunk, ChunkStream, CodecHandle, ContentBlock, CoreError,
    LlmRuntimeApi, ModelContextWindow, ModelInfo, ModelReply, ModelTargetOptions,
    PrepareCallOptions, PreparedCall, PreparedCallBackend, PreparedCompletion, ProtocolCodec,
    ProtocolProfile, RetryHint, RuntimeFuture, StopReason,
};
use std::num::NonZeroU32;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

pub const MODEL_ID: &str = "script-model";
pub const PROVIDER_ID: &str = "mock";
pub const USAGE: ModelUsage = ModelUsage {
    input_tokens: 7,
    output_tokens: 3,
    cached_input_tokens: 0,
    cost_micros: 0,
};

/// 目录插件测试用脚本 Provider：计数物理调用，返回固定文本终态。
pub struct ScriptProvider(pub Arc<AtomicUsize>);

impl core_contracts::KernelModelProvider for ScriptProvider {
    fn preflight(
        &self,
        _request: &core_contracts::KernelModelRequest<'_>,
        _context: &core_contracts::CallContext,
    ) -> Result<(), ErrorCategory> {
        Ok(())
    }
    fn text_provider_identity(&self) -> Option<core_contracts::TextProviderIdentity> {
        Some(core_contracts::TextProviderIdentity {
            plugin_id: "fixture.provider".into(),
            plugin_version: "1".into(),
            config_digest: [9; 32],
        })
    }
    fn approval_provider_identity(&self) -> Option<core_contracts::TextProviderIdentity> {
        self.text_provider_identity()
    }
    fn pins_dispatch_configuration(&self) -> bool {
        true
    }
    async fn complete(
        &self,
        _request: core_contracts::KernelModelRequest<'_>,
        _context: core_contracts::CallContext,
    ) -> Result<core_contracts::ModelReply, core_contracts::ModelFailure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(core_contracts::ModelReply {
            action: core_contracts::ModelAction::Final("fixture".into()),
            usage: USAGE,
        })
    }
}

pub fn hex_digest() -> Digest {
    Digest::new(DigestAlgorithm::Sha256Rfc8785, "a1".repeat(32)).unwrap()
}

pub fn binding() -> ModelBinding {
    ModelBinding {
        logical: ModelRef {
            provider_id: Some(PROVIDER_ID.into()),
            model_id: MODEL_ID.into(),
        },
        resolved: ModelRef {
            provider_id: Some(PROVIDER_ID.into()),
            model_id: MODEL_ID.into(),
        },
    }
}

pub fn prepare_request(
    turn: &str,
    run: &str,
) -> agent_runtime_contracts::agent_kernel::PrepareModelCall {
    use agent_runtime_contracts::agent_kernel::{
        AssembledContext, ContextMessage, PrepareModelCall,
    };
    let turn_id = TurnId::new(turn);
    let run_id = RunId::new(run);
    PrepareModelCall {
        schema_version: 1,
        turn_id: turn_id.clone(),
        run_id: run_id.clone(),
        attempt_id: AttemptId::new(format!("attempt-{run}")),
        model_request_id: format!("mreq-{run}"),
        binding: binding(),
        binding_digest: hex_digest(),
        context: AssembledContext {
            source_revision: Revision(1),
            referenced_facts: Vec::new(),
            messages: vec![ContextMessage {
                role: "user".into(),
                content: vec![ModelBlock::Text("hello script model".into())],
            }],
            tool_catalog_digest: hex_digest(),
            call_outcomes: Vec::new(),
        },
        barrier: BarrierReceipt {
            turn_id,
            run_id,
            reply_fact_id: None,
            revision: Revision(1),
            binding_digest: hex_digest(),
            outcome_commit_seqs: Vec::new(),
            outcome_digests: Vec::new(),
        },
        continuation: None,
    }
}

/// 观测器行为脚本。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ObserverMode {
    Accept,
    RejectDigest,
    RejectAttempt,
    Fail,
}

pub struct RecordingObserver {
    pub requests: Mutex<Vec<BeforeSendRequest>>,
    pub mode: ObserverMode,
}

impl RecordingObserver {
    pub fn new(mode: ObserverMode) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            mode,
        })
    }
    pub fn requests(&self) -> Vec<BeforeSendRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl BeforeSendObserver for RecordingObserver {
    fn before_send<'a>(
        &'a self,
        request: BeforeSendRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<ObservationAccepted, KernelError>> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request.clone());
            match self.mode {
                ObserverMode::Accept => Ok(ObservationAccepted {
                    model_request_id: request.descriptor.model_request_id,
                    attempt_id: request.descriptor.attempt_id,
                    request_digest: request.request_digest,
                }),
                ObserverMode::RejectDigest => Ok(ObservationAccepted {
                    model_request_id: request.descriptor.model_request_id,
                    attempt_id: request.descriptor.attempt_id,
                    request_digest: Digest::new(DigestAlgorithm::Sha256, "0".repeat(64)).unwrap(),
                }),
                ObserverMode::RejectAttempt => Ok(ObservationAccepted {
                    model_request_id: request.descriptor.model_request_id,
                    attempt_id: AttemptId::new("forged-attempt"),
                    request_digest: request.request_digest,
                }),
                ObserverMode::Fail => Err(KernelError::new(
                    KernelErrorCode::AuditUnavailable,
                    "audit seam unavailable",
                )),
            }
        })
    }
}

pub fn success_chunks(text: &str) -> Vec<Chunk> {
    vec![
        Chunk::TextDelta {
            block_index: 0,
            text: text.to_owned(),
        },
        Chunk::BlockCompleted {
            block_index: 0,
            block: ContentBlock::Text {
                text: text.to_owned(),
                citations: None,
                cache_control: None,
            },
        },
        Chunk::Usage(USAGE),
        Chunk::Finish(Ok(ModelReply {
            message_id: None,
            content: vec![ContentBlock::Text {
                text: text.to_owned(),
                citations: None,
                cache_control: None,
            }],
            usage: USAGE,
            finish: StopReason::EndTurn,
        })),
    ]
}

pub fn retryable_failure_chunks() -> Vec<Chunk> {
    vec![Chunk::Finish(Err(CallFailure::from(
        ErrorCategory::Unavailable,
    )))]
}

pub struct MockState {
    pub sends: AtomicUsize,
    pub sent_tools: Mutex<Vec<String>>,
    pub prepares: AtomicUsize,
    pub attempts: Mutex<Vec<Vec<Chunk>>>,
    /// 模拟传输最终编码正文声明的模型（漂移测试用）。
    pub wire_model: Mutex<String>,
}

pub struct MockRuntime {
    pub state: Arc<MockState>,
    pub prepare_error: Option<CoreError>,
    pub window_error: Option<CoreError>,
}

impl MockRuntime {
    pub fn new(attempts: Vec<Vec<Chunk>>) -> (Arc<MockState>, Self) {
        let state = Arc::new(MockState {
            sends: AtomicUsize::new(0),
            sent_tools: Mutex::default(),
            prepares: AtomicUsize::new(0),
            attempts: Mutex::new(attempts),
            wire_model: Mutex::new(MODEL_ID.to_owned()),
        });
        (
            state.clone(),
            Self {
                state,
                prepare_error: None,
                window_error: None,
            },
        )
    }
}

impl LlmRuntimeApi for MockRuntime {
    fn prepare_call(
        &self,
        _options: Option<PrepareCallOptions>,
        _signal: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        Box::pin(async move {
            self.state.prepares.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = self.prepare_error {
                return Err(error);
            }
            let attempts = std::mem::take(&mut *self.state.attempts.lock().unwrap());
            Ok(PreparedCall::new(
                ModelInfo {
                    model: binding().resolved,
                    capabilities: core_contracts::ModelCapabilities {
                        context_window: Some(8192),
                        ..core_contracts::ModelCapabilities::default()
                    },
                },
                RetryHint {
                    max_attempts: NonZeroU32::new(4).unwrap(),
                },
                None,
                MockBackend {
                    state: self.state.clone(),
                    attempts: Mutex::new(Some(attempts)),
                },
            ))
        })
    }

    fn model_context_window(
        &self,
        _target: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            if let Some(error) = self.window_error {
                return Err(error);
            }
            Ok(ModelContextWindow {
                model: binding().resolved,
                context_window: 8192,
                max_input_tokens: Some(6000),
                max_output_tokens: Some(2048),
            })
        })
    }

    fn register_codec(
        &self,
        _profile: ProtocolProfile,
        _codec: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        Err(CoreError::Unavailable {
            code: "UNSUPPORTED",
        })
    }
}

pub struct MockBinder {
    pub runtime: Arc<MockRuntime>,
    pub bind_error: Option<CoreError>,
}

impl codeagent_plugin_cac_llm::model_port::ModelRuntimeBinder for MockBinder {
    fn bind<'a>(
        &'a self,
        _context: core_contracts::CallContext,
        _target: ModelTargetOptions,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        if let Some(error) = self.bind_error {
            return Err(error);
        }
        Ok(Box::new(MockRuntime {
            state: self.runtime.state.clone(),
            prepare_error: self.runtime.prepare_error,
            window_error: self.runtime.window_error,
        }))
    }
}

struct MockBackend {
    state: Arc<MockState>,
    attempts: Mutex<Option<Vec<Vec<Chunk>>>>,
}

impl MockBackend {
    /// 模拟传输：构造最终编码字节，经与真实传输相同的收口受理后计数发送。
    async fn physical_send(&self, input: &AdapterCall) -> Result<(), CallFailure> {
        let model = self.state.wire_model.lock().unwrap().clone();
        let mut messages = Vec::new();
        for system in &input.system {
            messages.push(serde_json::json!({ "role": "system", "content": system.text }));
        }
        for message in &input.messages {
            let text = match &message.content {
                model_access_contracts::inference::MessageContent::Text(text) => text.clone(),
                model_access_contracts::inference::MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Text { text, .. } => text.clone(),
                        ContentBlock::Thinking { thinking, .. } => thinking.clone(),
                        _ => String::new(),
                    })
                    .collect::<Vec<_>>()
                    .join(""),
            };
            let role = match message.role {
                model_access_contracts::inference::Role::User => "user",
                model_access_contracts::inference::Role::Assistant => "assistant",
                _ => "user",
            };
            messages.push(serde_json::json!({ "role": role, "content": text }));
        }
        let body = serde_json::json!({ "model": model, "messages": messages, "stream": true });
        let encoded = agent_model_inference_support::json_post(
            "chat/completions",
            bytes::Bytes::from(serde_json::to_vec(&body).unwrap()),
            true,
        );
        if let Some(gate) = wire_gate::current() {
            gate.accept_final_send(&encoded).await?;
        }
        self.state
            .sent_tools
            .lock()
            .unwrap()
            .extend(input.tools.iter().map(|tool| tool.name.clone()));
        self.state.sends.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl PreparedCallBackend for MockBackend {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        let Some(mut attempts) = self.attempts.lock().unwrap().take() else {
            let mut failure = CallFailure::from(ErrorCategory::Conflict);
            failure.error_code =
                Some(model_access_contracts::inference::INVALID_PREPARED_CALL.to_owned());
            return Box::pin(futures_util::stream::iter([Chunk::Finish(Err(failure))]));
        };
        let state = self.state.clone();
        Box::pin(async_stream::stream! {
            let backend = MockBackend { state, attempts: Mutex::new(None) };
            let mut index = 0usize;
            while index < attempts.len() {
                let attempt = std::mem::take(&mut attempts[index]);
                if let Err(failure) = backend.physical_send(&input).await {
                    yield Chunk::Finish(Err(failure));
                    return;
                }
                let mut terminal = None;
                for chunk in attempt {
                    if let Chunk::Finish(result) = chunk {
                        terminal = Some(result);
                        break;
                    }
                    yield chunk;
                }
                match terminal {
                    Some(Err(failure))
                        if index + 1 < attempts.len()
                            && failure.usage.is_none()
                            && matches!(failure.category, ErrorCategory::Unavailable | ErrorCategory::RateLimited | ErrorCategory::Timeout) =>
                    {
                        // 未曝光可重试终态：内部消费，重开下一物理尝试。
                        index += 1;
                        continue;
                    }
                    Some(result) => {
                        yield Chunk::Finish(result);
                        return;
                    }
                    None => {
                        yield Chunk::Finish(Err(CallFailure::from(ErrorCategory::Validation)));
                        return;
                    }
                }
            }
            yield Chunk::Finish(Err(CallFailure::from(ErrorCategory::Validation)));
        })
    }

    fn complete(&self, input: AdapterCall) -> PreparedCompletion<'_> {
        Box::pin(async move {
            let mut stream = self.stream(input);
            while let Some(chunk) = stream.next().await {
                if let Chunk::Finish(result) = chunk {
                    return result;
                }
            }
            Err(CallFailure::from(ErrorCategory::Validation))
        })
    }
}
