//! 最终编码字节的唯一出站观测收口（WireSendGate）。
//!
//! 现有 HTTPS 传输没有出站观测收口点；本模块以最小触碰面在
//! HttpTransport::send（crate::transport）构造最终传输请求（加入凭据）
//! 之前插入同步受理：分配／核对物理 attempt_id、计算最终编码字节摘要、
//! 调用 BeforeSendObserver、受理后复核摘要。观测失败或摘要不一致即
//! 拒绝发送（ModelRequestChanged／AuditUnavailable），凭据永不进入观测视图。
//!
//! 传递方式沿用本仓既有 ObserveWire（agent_model_inference_support::observation）
//! 的请求作用域 task-local 先例：适配层在轮询分发流／complete Future 时
//! 设置作用域，传输层在发送入口读取；未设置作用域的既有调用方行为不变。
//! 物理重试在同一轮询任务内重开流，作用域覆盖每次真实出站。

use agent_runtime_contracts::agent_kernel::{
    AuditPolicy, BeforeSendObserver, BeforeSendRequest, EncodedRequestView, ModelCallDescriptor,
    ModelDispatchKind, ObservationAccepted,
};
use core_contracts::TurnId;
use core_contracts::agent_kernel::{AttemptId, KernelErrorCode, RunId};
use model_access_contracts::inference::{CallFailure, EncodedRequest};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};

use super::digest::raw_bytes_digest;
use super::evidence::{
    BeforeSendReceipt, ExposureCategory, ExposureEvidence, ModelDispatchEvidence,
};

/// 观测后摘要不一致的受控错误码（映射 KernelErrorCode::ModelRequestChanged）。
pub const GATE_MODEL_REQUEST_CHANGED: &str = "MODEL_REQUEST_CHANGED";
/// 审计接缝不可用的受控错误码（映射 KernelErrorCode::AuditUnavailable）。
pub const GATE_AUDIT_UNAVAILABLE: &str = "AUDIT_UNAVAILABLE";

tokio::task_local! {
    static WIRE_SEND_GATE: WireSendGate;
}

/// 读取当前请求作用域内的收口；未设置时返回 None（既有路径不变）。
pub fn current() -> Option<WireSendGate> {
    WIRE_SEND_GATE.try_with(Clone::clone).ok()
}

/// 一次逻辑分发的收口状态；stream 与 complete 共享同一份。
#[derive(Clone)]
pub struct WireSendGate {
    state: Arc<GateState>,
}

struct GateState {
    descriptor: ModelCallDescriptor,
    observer: Arc<dyn BeforeSendObserver>,
    audit: AuditPolicy,
    resolved_model_id: String,
    turn_id: TurnId,
    run_id: RunId,
    dispatch_kind: Mutex<Option<ModelDispatchKind>>,
    sends: AtomicU64,
    receipts: Mutex<Vec<BeforeSendReceipt>>,
    exposure: Mutex<ExposureState>,
    last_attempt: Mutex<AttemptId>,
}

#[derive(Default)]
struct ExposureState {
    body_exposed: bool,
    trusted_usage: bool,
    visible_chunks: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn gate_failure(error_code: &'static str) -> CallFailure {
    let mut failure = CallFailure::from(core_contracts::ErrorCategory::Conflict);
    failure.error_code = Some(error_code.to_owned());
    failure
}

impl WireSendGate {
    /// 以 prepare 冻结的描述符和观测器创建收口。
    pub(crate) fn new(
        descriptor: ModelCallDescriptor,
        observer: Arc<dyn BeforeSendObserver>,
        audit: AuditPolicy,
        resolved_model_id: String,
        turn_id: TurnId,
        run_id: RunId,
    ) -> Self {
        let attempt = descriptor.attempt_id.clone();
        Self {
            state: Arc::new(GateState {
                descriptor,
                observer,
                audit,
                resolved_model_id,
                turn_id,
                run_id,
                dispatch_kind: Mutex::new(None),
                sends: AtomicU64::new(0),
                receipts: Mutex::new(Vec::new()),
                exposure: Mutex::new(ExposureState::default()),
                last_attempt: Mutex::new(attempt),
            }),
        }
    }

    /// 在轮询 future 时把收口绑定到当前任务；传输发送入口据此受理。
    pub async fn scope<F: std::future::Future>(&self, future: F) -> F::Output {
        WIRE_SEND_GATE.scope(self.clone(), future).await
    }

    pub(crate) fn set_dispatch_kind(&self, kind: ModelDispatchKind) {
        *lock(&self.state.dispatch_kind) = Some(kind);
    }

    /// 最近一次物理发送的 attempt 标识（首次发送前为 prepare 冻结值）。
    pub fn last_attempt_id(&self) -> AttemptId {
        lock(&self.state.last_attempt).clone()
    }

    /// 记录非空正文进入公开投影。
    pub fn mark_body_exposed(&self) {
        let mut exposure = lock(&self.state.exposure);
        exposure.body_exposed = true;
        exposure.visible_chunks = exposure.visible_chunks.saturating_add(1);
    }

    /// 记录可信用量。
    pub fn mark_trusted_usage(&self) {
        lock(&self.state.exposure).trusted_usage = true;
    }

    /// 当前曝光证据（即时局部证据，不是崩溃后的未曝光证明）。
    pub fn exposure_evidence(&self) -> ExposureEvidence {
        let exposure = lock(&self.state.exposure);
        ExposureEvidence {
            run_id: self.state.run_id.clone(),
            model_request_id: self.state.descriptor.model_request_id.clone(),
            attempt_id: self.last_attempt_id(),
            category: if exposure.body_exposed {
                ExposureCategory::BodyExposed
            } else {
                ExposureCategory::NotExposed
            },
            visible_chunks: exposure.visible_chunks,
            trusted_usage: exposure.trusted_usage,
            send_count: self.state.sends.load(Ordering::Acquire),
        }
    }

    /// 已受理的物理发送回执（每次真实出站一份）。
    pub fn dispatch_receipts(&self) -> Vec<BeforeSendReceipt> {
        lock(&self.state.receipts).clone()
    }

    /// 唯一发送入口的同步受理：观测最终编码字节，复核摘要后才允许发送。
    ///
    /// 调用方（传输）在构造含凭据的最终请求之前调用；拒绝时返回
    /// 不可重试的终态失败，调用方不得发送。观测视图只含最终正文与
    /// content-type，认证值与秘密请求头在观测之后才加入传输请求。
    // CallFailure 是锁定契约类型（与既有 inference 路径同形），不在收口接缝装箱。
    #[allow(clippy::result_large_err)]
    pub async fn accept_final_send(
        &self,
        encoded: &EncodedRequest,
    ) -> Result<BeforeSendReceipt, CallFailure> {
        let state = &self.state;
        let index = state.sends.fetch_add(1, Ordering::AcqRel);
        if index == u64::MAX {
            return Err(gate_failure(GATE_MODEL_REQUEST_CHANGED));
        }
        // 每次物理出站分配唯一 attempt_id：首次沿用 prepare 冻结的物理
        // attempt 标识，后续物理重试分配新的派生标识。
        let attempt_id = if index == 0 {
            state.descriptor.attempt_id.clone()
        } else {
            AttemptId::new(format!("{}:p{index}", state.descriptor.attempt_id.as_str()))
        };
        let body: serde_json::Value = serde_json::from_slice(&encoded.body)
            .map_err(|_| gate_failure(GATE_AUDIT_UNAVAILABLE))?;
        // 模型绑定复核：最终正文声明的模型必须与冻结绑定一致。
        if let Some(model) = body.get("model").and_then(serde_json::Value::as_str)
            && model != state.resolved_model_id
        {
            return Err(gate_failure(GATE_MODEL_REQUEST_CHANGED));
        }
        let content_type = encoded
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| "application/json".to_owned());
        let digest_before =
            raw_bytes_digest(&encoded.body).map_err(|_| gate_failure(GATE_AUDIT_UNAVAILABLE))?;
        let descriptor = ModelCallDescriptor {
            model_request_id: state.descriptor.model_request_id.clone(),
            attempt_id: attempt_id.clone(),
            request_digest: digest_before.clone(),
            binding_digest: state.descriptor.binding_digest.clone(),
            continuation: state.descriptor.continuation.clone(),
        };
        let request = BeforeSendRequest {
            descriptor,
            encoded_request: EncodedRequestView {
                content_type,
                body: body.clone(),
            },
            request_digest: digest_before.clone(),
            audit: state.audit,
        };
        let accepted: ObservationAccepted =
            state.observer.before_send(request).await.map_err(|error| {
                if error.code == KernelErrorCode::ModelRequestChanged {
                    gate_failure(GATE_MODEL_REQUEST_CHANGED)
                } else {
                    gate_failure(GATE_AUDIT_UNAVAILABLE)
                }
            })?;
        // 受理后复核：身份、attempt 与摘要必须与本次物理发送一致。
        if accepted.model_request_id != state.descriptor.model_request_id
            || accepted.attempt_id != attempt_id
            || accepted.request_digest != digest_before
        {
            return Err(gate_failure(GATE_MODEL_REQUEST_CHANGED));
        }
        // 观测后再次计算摘要；不一致即 ModelRequestChanged，不发送。
        let digest_after =
            raw_bytes_digest(&encoded.body).map_err(|_| gate_failure(GATE_AUDIT_UNAVAILABLE))?;
        if digest_after != digest_before {
            return Err(gate_failure(GATE_MODEL_REQUEST_CHANGED));
        }
        let dispatch_kind = lock(&state.dispatch_kind).unwrap_or(ModelDispatchKind::Stream);
        let dispatch = ModelDispatchEvidence {
            turn_id: state.turn_id.clone(),
            run_id: state.run_id.clone(),
            model_request_id: state.descriptor.model_request_id.clone(),
            attempt_id: attempt_id.clone(),
            request_digest: digest_before.clone(),
            binding_digest: state.descriptor.binding_digest.clone(),
            dispatch_kind,
            streaming: encoded.streaming,
        };
        let receipt = BeforeSendReceipt {
            attempt_id: attempt_id.clone(),
            model_request_id: state.descriptor.model_request_id.clone(),
            request_digest: digest_before,
            binding_digest: state.descriptor.binding_digest.clone(),
            dispatch_kind,
            occurred_at_ms: now_ms(),
            dispatch,
        };
        lock(&state.receipts).push(receipt.clone());
        *lock(&state.last_attempt) = attempt_id;
        Ok(receipt)
    }
}
