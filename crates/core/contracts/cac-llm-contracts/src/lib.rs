//! `cac-llm` 模型请求的 waterfall 契约。
//!
//! 模型出站调用在适配器层按请求阶段发布这些事件：请求前、请求发起、流式分片、
//! 内容块完成、用量更新、请求结束与请求报错。所有事件都携带请求级
//! [`CancellationToken`](core_contracts::CancellationToken)，订阅方调用
//! [`CancellationToken::cancel`](core_contracts::CancellationToken::cancel)
//! 即可打断当前模型请求。所有决策输出都带 `abort` 与 `error`：`abort` 以
//! 取消类别终止请求，`error` 以订阅方给出的类别、`code` 与 `reason` 终止请求。

mod chunk;
mod control;
pub mod events;
mod failure;
mod request;
pub mod request_log;
pub mod services;

pub use chunk::{
    ModelBlockArgs, ModelBlockEvent, ModelBlockOutput, ModelChunkArgs, ModelChunkEvent,
    ModelChunkOutput, ModelChunkView, ModelUsageArgs, ModelUsageEvent, ModelUsageOutput,
};
pub use control::{MODEL_HOOK_ABORTED, MODEL_HOOK_FAILED, ModelHookControl, ModelHookError};
pub use failure::{
    ModelFailureView, ModelReplyView, ModelRequestFailedArgs, ModelRequestFailedEvent,
    ModelRequestFailedOutput, ModelRequestFinishedArgs, ModelRequestFinishedEvent,
    ModelRequestFinishedOutput,
};
pub use request::{
    ModelRequestBeforeArgs, ModelRequestBeforeEvent, ModelRequestBeforeOutput,
    ModelRequestRetriedArgs, ModelRequestRetriedEvent, ModelRequestStartedArgs,
    ModelRequestStartedEvent, ModelRequestView,
};
