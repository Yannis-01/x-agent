use core_contracts::CancellationToken;
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::*;
use std::{num::NonZeroU32, sync::Arc};

pub struct TestModel<F>(pub F);

impl<F> LlmRuntimeApi for TestModel<F>
where
    F: Fn(AdapterCall) -> ChunkStream + Clone + Send + Sync + 'static,
{
    fn prepare_call(
        &self,
        _: Option<PrepareCallOptions>,
        _: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        let dispatch = self.0.clone();
        Box::pin(async move {
            Ok(PreparedCall::new(
                ModelInfo {
                    model: ModelRef {
                        provider_id: "test".into(),
                        model_id: "test".into(),
                    },
                    capabilities: Default::default(),
                },
                RetryHint {
                    max_attempts: NonZeroU32::MIN,
                },
                None,
                dispatch,
            ))
        })
    }

    fn model_context_window(
        &self,
        _: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        unreachable!()
    }

    fn register_codec(
        &self,
        _: ProtocolProfile,
        _: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        unreachable!()
    }
}

pub fn text_reply(text: String) -> Chunk {
    Chunk::Finish(Ok(ModelReply {
        content: vec![ContentBlock::Text {
            text,
            citations: None,
            cache_control: None,
        }],
        finish: StopReason::EndTurn,
        usage: ModelUsage::default(),
    }))
}

#[allow(dead_code)]
pub fn echo(call: AdapterCall) -> ChunkStream {
    let input = call
        .messages
        .iter()
        .rev()
        .find_map(|message| match &message.content {
            MessageContent::Text(text) if message.role == Role::User => Some(text.as_str()),
            _ => None,
        })
        .unwrap();
    stream::iter([text_reply(format!("echo: {input}"))]).boxed()
}
