use super::{ModelHookBus, aborted_failure, failure_from_hook};
use cac_llm_contracts::{
    ModelFailureView, ModelReplyView, ModelRequestFailedArgs, ModelRequestFailedEvent,
    ModelRequestFailedOutput, ModelRequestFinishedArgs, ModelRequestFinishedEvent,
    ModelRequestFinishedOutput, ModelRequestView,
};
use core_contracts::{CancellationToken, ModelRef};
use model_access_contracts::inference::{AdapterCall, CallFailure, CallPurpose, ModelReply};

/// 终态 hook 的归约结果。
#[allow(clippy::large_enum_variant)]
pub(crate) enum TerminalOutcome<T> {
    /// 使用最终值结束。
    Done(T),
    /// 按改写后的请求重试。
    Retry {
        request: ModelRequestView,
        call: Option<AdapterCall>,
    },
}

impl ModelHookBus {
    /// 派发 `post/model-request`。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn finished(
        &self,
        model: &ModelRef,
        purpose: CallPurpose,
        attempt: u32,
        request: &ModelRequestView,
        call: Option<&AdapterCall>,
        reply: ModelReply,
        cancellation: &CancellationToken,
        allow_retry: bool,
    ) -> Result<TerminalOutcome<ModelReply>, CallFailure> {
        if !self.has_listeners::<ModelRequestFinishedEvent>() {
            return Ok(TerminalOutcome::Done(reply));
        }
        let args = ModelRequestFinishedArgs {
            model: model.clone(),
            purpose,
            attempt,
            request: request.clone(),
            call: call.cloned(),
            reply: ModelReplyView::from_reply(&reply),
            cancellation: cancellation.clone(),
        };
        let output = self
            .context
            .waterfall::<ModelRequestFinishedEvent, _, _>(args, |args| async move {
                Ok(ModelRequestFinishedOutput {
                    abort: false,
                    error: None,
                    reply: Some(args.reply),
                    retry: None,
                    retry_call: None,
                })
            })
            .await;
        match output {
            Ok(output) => resolve_finished(output, request, reply, allow_retry),
            Err(_) => Ok(TerminalOutcome::Done(reply)),
        }
    }

    /// 派发 `model-request/failed`。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn failed(
        &self,
        model: &ModelRef,
        purpose: CallPurpose,
        attempt: u32,
        request: &ModelRequestView,
        call: Option<&AdapterCall>,
        failure: CallFailure,
        cancellation: &CancellationToken,
        allow_retry: bool,
    ) -> Result<TerminalOutcome<CallFailure>, CallFailure> {
        if !self.has_listeners::<ModelRequestFailedEvent>() {
            return Ok(TerminalOutcome::Done(failure));
        }
        let args = ModelRequestFailedArgs {
            model: model.clone(),
            purpose,
            attempt,
            request: request.clone(),
            call: call.cloned(),
            failure: ModelFailureView::from_call_failure(&failure),
            cancellation: cancellation.clone(),
        };
        let output = self
            .context
            .waterfall::<ModelRequestFailedEvent, _, _>(args, |args| async move {
                Ok(ModelRequestFailedOutput {
                    abort: false,
                    error: None,
                    failure: Some(args.failure),
                    retry: None,
                    retry_call: None,
                })
            })
            .await;
        match output {
            Ok(output) => resolve_failed(output, request, failure, allow_retry),
            Err(_) => Ok(TerminalOutcome::Done(failure)),
        }
    }
}

fn resolve_finished(
    output: ModelRequestFinishedOutput,
    request: &ModelRequestView,
    reply: ModelReply,
    allow_retry: bool,
) -> Result<TerminalOutcome<ModelReply>, CallFailure> {
    if let Some(error) = output.error.as_ref() {
        return Err(failure_from_hook(error));
    }
    if output.abort {
        return Err(aborted_failure());
    }
    if let Some(retry) = output.retry.filter(|_| allow_retry) {
        return Ok(TerminalOutcome::Retry {
            request: retry,
            call: output.retry_call,
        });
    }
    if let Some(call) = output.retry_call.filter(|_| allow_retry) {
        return Ok(TerminalOutcome::Retry {
            request: request.clone(),
            call: Some(call),
        });
    }
    Ok(TerminalOutcome::Done(
        output.reply.map(ModelReply::from).unwrap_or(reply),
    ))
}

fn resolve_failed(
    output: ModelRequestFailedOutput,
    request: &ModelRequestView,
    failure: CallFailure,
    allow_retry: bool,
) -> Result<TerminalOutcome<CallFailure>, CallFailure> {
    if let Some(error) = output.error.as_ref() {
        return Err(failure_from_hook(error));
    }
    if output.abort {
        return Err(aborted_failure());
    }
    // A timeout ends this call even if a failed hook supplied a replacement request.
    if failure.category == core_contracts::ErrorCategory::Timeout {
        return Ok(TerminalOutcome::Done(failure));
    }
    if let Some(retry) = output.retry.filter(|_| allow_retry) {
        return Ok(TerminalOutcome::Retry {
            request: retry,
            call: output.retry_call,
        });
    }
    if let Some(call) = output.retry_call.filter(|_| allow_retry) {
        return Ok(TerminalOutcome::Retry {
            request: request.clone(),
            call: Some(call),
        });
    }
    Ok(TerminalOutcome::Done(
        output
            .failure
            .map(ModelFailureView::into_call_failure)
            .unwrap_or(failure),
    ))
}
