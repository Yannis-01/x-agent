//! Single-dispatch execution for an already bound model route.
use core_contracts::{ErrorCategory, ModelFailure, ModelFailureDetail};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, CallFailure, Chunk, ChunkStream, INVALID_PREPARED_CALL, ModelInfo, PreparedCall,
    PreparedCallBackend, PreparedCompletion, RetryHint,
};
use std::sync::Mutex;

type Dispatch = Box<dyn FnOnce(AdapterCall) -> ChunkStream + Send>;

pub(super) fn prepare_dispatch(
    info: ModelInfo,
    retry: RetryHint,
    dispatch: impl FnOnce(AdapterCall) -> ChunkStream + Send + 'static,
) -> PreparedCall {
    PreparedCall::new(
        info,
        retry,
        None,
        SingleDispatch(Mutex::new(Some(Box::new(dispatch)))),
    )
}

struct SingleDispatch(Mutex<Option<Dispatch>>);

impl PreparedCallBackend for SingleDispatch {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        let Some(dispatch) = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        else {
            return failed(already_dispatched());
        };
        Box::pin(
            stream::once(async move {
                if input.signal.is_cancelled() {
                    return failed(ErrorCategory::Cancelled.into());
                }
                let source = dispatch(input);
                Box::pin(stream::unfold(Some(source), |source| async {
                    let mut source = source?;
                    match source.next().await {
                        Some(chunk @ Chunk::Finish(_)) => Some((chunk, None)),
                        Some(chunk) => Some((chunk, Some(source))),
                        None => Some((Chunk::Finish(Err(truncated())), None)),
                    }
                })) as ChunkStream
            })
            .flatten(),
        )
    }

    fn complete(&self, input: AdapterCall) -> PreparedCompletion<'_> {
        Box::pin(async move {
            let mut stream = self.stream(input);
            while let Some(chunk) = stream.next().await {
                if let Chunk::Finish(reply) = chunk {
                    return reply;
                }
            }
            Err(truncated())
        })
    }
}

fn already_dispatched() -> CallFailure {
    let mut failure = CallFailure::from(ErrorCategory::Conflict);
    failure.error_code = Some(INVALID_PREPARED_CALL.to_owned());
    failure
}

fn truncated() -> CallFailure {
    ModelFailure::from_detail(ModelFailureDetail::Truncated).into()
}

fn failed(error: CallFailure) -> ChunkStream {
    Box::pin(stream::iter([Chunk::Finish(Err(error))]))
}

#[cfg(test)]
#[path = "../tests/unit/prepared_call.rs"]
mod tests;
