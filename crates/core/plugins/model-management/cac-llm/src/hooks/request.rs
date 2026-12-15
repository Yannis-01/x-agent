use super::{ModelHookBus, aborted_failure, failure_from_hook};
use cac_llm_contracts::{
    ModelRequestBeforeArgs, ModelRequestBeforeEvent, ModelRequestBeforeOutput,
    ModelRequestRetriedArgs, ModelRequestRetriedEvent, ModelRequestStartedArgs,
    ModelRequestStartedEvent, ModelRequestView,
};
use core_contracts::{CancellationToken, ModelRef};
use model_access_contracts::inference::{AdapterCall, CallFailure, CallPurpose, EncodedRequest};

/// 请求前 hook 通过后的实际请求。
#[derive(Clone)]
pub(crate) struct BeforeResolution {
    pub(crate) request: ModelRequestView,
    pub(crate) call: Option<AdapterCall>,
    pub(crate) call_modified: bool,
}

impl ModelHookBus {
    /// 派发 `pre/model-request`，返回实际发送的请求与结构化载荷。
    pub(crate) async fn before(
        &self,
        model: &ModelRef,
        purpose: CallPurpose,
        attempt: u32,
        request: &EncodedRequest,
        call: Option<&AdapterCall>,
        cancellation: &CancellationToken,
    ) -> Result<BeforeResolution, CallFailure> {
        let original = BeforeResolution {
            request: ModelRequestView::from_encoded(request),
            call: call.cloned(),
            call_modified: false,
        };
        if !self.has_listeners::<ModelRequestBeforeEvent>() {
            return Ok(original);
        }
        let args = ModelRequestBeforeArgs {
            model: model.clone(),
            purpose,
            attempt,
            request: original.request.clone(),
            call: original.call.clone(),
            cancellation: cancellation.clone(),
        };
        let output = self
            .context
            .waterfall::<ModelRequestBeforeEvent, _, _>(args, |args| async move {
                Ok(ModelRequestBeforeOutput {
                    abort: false,
                    error: None,
                    request: Some(args.request),
                    call: args.call,
                })
            })
            .await;
        match output {
            Ok(output) => {
                if let Some(error) = output.error.as_ref() {
                    return Err(failure_from_hook(error));
                }
                if output.abort {
                    return Err(aborted_failure());
                }
                Ok(BeforeResolution {
                    request: output.request.unwrap_or(original.request),
                    call: output.call.or(original.call),
                    call_modified: true,
                })
            }
            // 单个订阅方故障不能中断模型调用，按原请求继续。
            Err(_) => Ok(original),
        }
    }

    /// 通知请求已经发出。
    pub(crate) fn started(
        &self,
        model: &ModelRef,
        attempt: u32,
        request: &ModelRequestView,
        cancellation: &CancellationToken,
    ) {
        let _ = self
            .context
            .emit::<ModelRequestStartedEvent>(ModelRequestStartedArgs {
                model: model.clone(),
                attempt,
                request: request.clone(),
                cancellation: cancellation.clone(),
            });
    }

    /// 通知订阅方要求的下一次尝试即将开始。
    pub(crate) fn retried(
        &self,
        model: &ModelRef,
        purpose: CallPurpose,
        attempt: u32,
        request: &ModelRequestView,
        cancellation: &CancellationToken,
    ) {
        let _ = self
            .context
            .emit::<ModelRequestRetriedEvent>(ModelRequestRetriedArgs {
                model: model.clone(),
                attempt,
                purpose,
                request: request.clone(),
                cancellation: cancellation.clone(),
            });
    }
}
