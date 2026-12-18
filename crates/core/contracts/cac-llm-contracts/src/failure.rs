use crate::control::{ModelHookControl, ModelHookError};
use crate::request::ModelRequestView;
use cordis_rs::Event;
use core_contracts::{
    CancellationToken, ErrorCategory, ModelFailure, ModelFailureDetail, ModelRef,
};
use model_access_contracts::inference::{
    AdapterCall, CallFailure, CallPurpose, ContentBlock, LimitKind, ModelReply, ModelUsage,
    StopReason, TerminalRecoveryHint,
};
use std::time::Instant;

/// 契约已公开、可由归一化错误码认出的失败细节；契约新增细节时需要同步补充。
///
/// 不含 [`ModelFailureDetail::Unknown`]：它的公开码 `unknown` 同时是没有细节的内核失败的
/// 公开码，无法据此判断失败是否带有细节。
const KNOWN_DETAILS: [ModelFailureDetail; 10] = [
    ModelFailureDetail::AuthExpired,
    ModelFailureDetail::ContextWindowExceeded,
    ModelFailureDetail::Network,
    ModelFailureDetail::OutputLimitExceedsWindow,
    ModelFailureDetail::Overloaded,
    ModelFailureDetail::PolicyDenied,
    ModelFailureDetail::Protocol,
    ModelFailureDetail::QuotaExhausted,
    ModelFailureDetail::RequestPayloadTooLarge,
    ModelFailureDetail::Truncated,
];

/// 视图里的归一化错误码对应的失败细节。
///
/// [`CallFailure`] 只在由内核失败构造时带上失败细节，且该字段对外不可见；视图按公开的
/// 归一化错误码把它补回来，经过监听往返的失败才不会退化成只有错误类别。
fn detail_for(error_code: &str) -> Option<ModelFailureDetail> {
    KNOWN_DETAILS
        .iter()
        .copied()
        .find(|detail| ModelFailure::from_detail(*detail).public_code() == error_code)
}

/// 成功终态的可改写视图。
#[derive(Clone, Debug, PartialEq)]
pub struct ModelReplyView {
    /// 回复标识。
    pub message_id: Option<String>,
    /// 最终有序内容块。
    pub content: Vec<ContentBlock>,
    /// 本次调用用量。
    pub usage: ModelUsage,
    /// 停止原因。
    pub finish: StopReason,
}

impl ModelReplyView {
    /// 从模型回复生成视图。
    pub fn from_reply(reply: &ModelReply) -> Self {
        Self {
            message_id: reply.message_id.clone(),
            content: reply.content.clone(),
            usage: reply.usage,
            finish: reply.finish.clone(),
        }
    }
}

impl From<ModelReplyView> for ModelReply {
    fn from(value: ModelReplyView) -> Self {
        Self {
            message_id: value.message_id,
            content: value.content,
            usage: value.usage,
            finish: value.finish,
        }
    }
}

/// 失败终态的可改写视图。
#[derive(Clone, Debug)]
pub struct ModelFailureView {
    /// 失败类别。
    pub category: ErrorCategory,
    /// 已知用量。
    pub usage: Option<ModelUsage>,
    /// 建议最早重试时间。
    pub retry_after: Option<Instant>,
    /// 触发限制类型。
    pub limit_kind: Option<LimitKind>,
    /// 上游给出的重试建议。
    pub retry_advice: Option<bool>,
    /// 上游是否要求切换模型。
    pub switch_requested: bool,
    /// 上游扣留内容。
    pub withheld: Option<String>,
    /// 归一化错误码。
    pub error_code: Option<String>,
    /// 来源专用错误码。
    pub upstream_error_code: Option<String>,
    /// 恢复建议。
    pub recovery_hint: Option<TerminalRecoveryHint>,
    /// 上游 HTTP 状态。
    pub status_code: Option<u16>,
    /// 上游响应头。
    pub headers: Vec<(String, String)>,
    /// 原始错误内容。
    pub raw_error: Option<String>,
}

impl ModelFailureView {
    /// 从结构化调用失败生成视图。
    pub fn from_call_failure(failure: &CallFailure) -> Self {
        Self {
            category: failure.category,
            usage: failure.usage,
            retry_after: failure.retry_after,
            limit_kind: failure.limit_kind,
            retry_advice: failure.retry_advice,
            switch_requested: failure.switch_requested,
            withheld: failure.withheld.clone(),
            error_code: failure.error_code.clone(),
            upstream_error_code: failure.upstream_error_code.clone(),
            recovery_hint: failure.recovery_hint,
            status_code: failure.status_code,
            headers: failure.headers.clone(),
            raw_error: failure.raw_error.clone(),
        }
    }

    /// 转回结构化调用失败。
    /// 失败细节按归一化错误码补回，其余字段取自视图。
    pub fn into_call_failure(self) -> CallFailure {
        let mut failure = match self.error_code.as_deref().and_then(detail_for) {
            Some(detail) => ModelFailure::from_detail(detail).into(),
            None => CallFailure::from(self.category),
        };
        failure.usage = self.usage;
        failure.retry_after = self.retry_after;
        failure.limit_kind = self.limit_kind;
        failure.retry_advice = self.retry_advice;
        failure.switch_requested = self.switch_requested;
        failure.withheld = self.withheld;
        failure.error_code = self.error_code;
        failure.upstream_error_code = self.upstream_error_code;
        failure.recovery_hint = self.recovery_hint;
        failure.status_code = self.status_code;
        failure.headers = self.headers;
        failure.raw_error = self.raw_error;
        failure
    }

    /// 从内核失败生成视图。内核失败不携带自定义错误码，`error_code` 取公开码。
    pub fn from_kernel_failure(failure: &ModelFailure) -> Self {
        Self {
            category: failure.category,
            usage: failure.usage,
            retry_after: None,
            limit_kind: None,
            retry_advice: None,
            switch_requested: false,
            withheld: None,
            error_code: Some(failure.public_code().to_owned()),
            upstream_error_code: None,
            recovery_hint: None,
            status_code: failure.upstream_status(),
            headers: Vec::new(),
            raw_error: None,
        }
    }

    /// 转回内核失败。未改写的视图应优先使用原失败对象，避免丢失细节。
    /// 失败细节按归一化错误码补回。
    pub fn into_kernel_failure(self) -> ModelFailure {
        let mut failure = match self.error_code.as_deref().and_then(detail_for) {
            Some(detail) => ModelFailure::from_detail(detail),
            None => ModelFailure::from(self.category),
        }
        .with_usage(self.usage);
        failure.category = self.category;
        if let Some(status) = self.status_code {
            failure = failure.with_upstream_status(status);
        }
        failure
    }
}

/// 请求成功结束时发布的 `post/model-request` waterfall。
pub struct ModelRequestFinishedEvent;

impl Event for ModelRequestFinishedEvent {
    const NAME: &'static str = "post/model-request";
    type Args = ModelRequestFinishedArgs;
    type Output = ModelRequestFinishedOutput;
}

/// `post/model-request` 的入参。
#[derive(Clone)]
pub struct ModelRequestFinishedArgs {
    /// 已解析的模型标识。
    pub model: ModelRef,
    /// 本次调用用途。
    pub purpose: CallPurpose,
    /// 本次逻辑调用的尝试序号。
    pub attempt: u32,
    /// 实际发出的请求快照。
    pub request: ModelRequestView,
    /// 结构化调用载荷；内核兼容路径为 `None`。
    pub call: Option<AdapterCall>,
    /// 成功的模型回复。
    pub reply: ModelReplyView,
    /// 本次模型请求的取消令牌。
    pub cancellation: CancellationToken,
}

/// `post/model-request` 的决策。
#[derive(Clone, Default)]
pub struct ModelRequestFinishedOutput {
    /// 是否中止请求。
    pub abort: bool,
    /// 以自定义错误结束请求。
    pub error: Option<ModelHookError>,
    /// 改写后的回复。
    pub reply: Option<ModelReplyView>,
    /// 改写请求体并重试。
    pub retry: Option<ModelRequestView>,
    /// 改写结构化调用载荷并重试。
    pub retry_call: Option<AdapterCall>,
}

impl ModelHookControl for ModelRequestFinishedOutput {
    fn abort(&self) -> bool {
        self.abort
    }

    fn error(&self) -> Option<&ModelHookError> {
        self.error.as_ref()
    }
}

#[cfg(test)]
#[path = "../tests/unit/failure.rs"]
mod tests;

/// 请求失败时发布的 `model-request/failed` waterfall。
pub struct ModelRequestFailedEvent;

impl Event for ModelRequestFailedEvent {
    const NAME: &'static str = "model-request/failed";
    type Args = ModelRequestFailedArgs;
    type Output = ModelRequestFailedOutput;
}

/// `model-request/failed` 的入参。
#[derive(Clone)]
pub struct ModelRequestFailedArgs {
    /// 已解析的模型标识。
    pub model: ModelRef,
    /// 本次调用用途。
    pub purpose: CallPurpose,
    /// 本次逻辑调用的尝试序号。
    pub attempt: u32,
    /// 实际发出的请求快照。
    pub request: ModelRequestView,
    /// 结构化调用载荷；内核兼容路径为 `None`。
    pub call: Option<AdapterCall>,
    /// 失败终态。
    pub failure: ModelFailureView,
    /// 本次模型请求的取消令牌。
    pub cancellation: CancellationToken,
}

/// `model-request/failed` 的决策。
#[derive(Clone, Default)]
pub struct ModelRequestFailedOutput {
    /// 是否中止请求。
    pub abort: bool,
    /// 以自定义错误结束请求。
    pub error: Option<ModelHookError>,
    /// 改写后的失败。
    pub failure: Option<ModelFailureView>,
    /// 改写请求体并重试。
    pub retry: Option<ModelRequestView>,
    /// 改写结构化调用载荷并重试。
    pub retry_call: Option<AdapterCall>,
}

impl ModelHookControl for ModelRequestFailedOutput {
    fn abort(&self) -> bool {
        self.abort
    }

    fn error(&self) -> Option<&ModelHookError> {
        self.error.as_ref()
    }
}
