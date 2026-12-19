use super::{ModelHookBus, aborted_failure, failure_from_hook};
use cac_llm_contracts::{
    ModelRequestBeforeArgs, ModelRequestBeforeEvent, ModelRequestBeforeOutput,
    ModelRequestRetriedArgs, ModelRequestRetriedEvent, ModelRequestStartedArgs,
    ModelRequestStartedEvent, ModelRequestView,
};
use core_contracts::{CancellationToken, ModelRef};
use model_access_contracts::inference::{AdapterCall, CallFailure, CallPurpose};

impl ModelHookBus {
    /// 派发 `pre/model-request`。未返回的字段沿用输入，是否改写由发送端在编码后判断。
    pub(crate) async fn before(
        &self,
        model: &ModelRef,
        purpose: CallPurpose,
        attempt: u32,
        request: &ModelRequestView,
        call: Option<&AdapterCall>,
        cancellation: &CancellationToken,
    ) -> Result<ModelRequestBeforeOutput, CallFailure> {
        if !self.has_listeners::<ModelRequestBeforeEvent>() {
            return Ok(ModelRequestBeforeOutput::default());
        }
        let args = ModelRequestBeforeArgs {
            model: model.clone(),
            purpose,
            attempt,
            request: request.clone(),
            call: call.cloned(),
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
                Ok(output)
            }
            // 单个订阅方故障不能中断模型调用，按原请求继续。
            Err(_) => Ok(ModelRequestBeforeOutput::default()),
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
