use cordis_rs::{Plugin, PluginRunContext, Service};
use core_contracts::{CallContext, CancellationToken, ModelRouteScope};
use futures_util::{StreamExt, stream};
use model_access_contracts::{
    inference::*,
    services::{LlmRuntimeBinder, LlmRuntimeService},
};
use std::{
    convert::Infallible,
    io,
    num::NonZeroU32,
    sync::{Arc, Mutex},
};

pub struct TestModel<F>(pub F);

impl<F> LlmRuntimeBinder for TestModel<F>
where
    F: Fn(AdapterCall) -> ChunkStream + Clone + Send + Sync + 'static,
{
    fn bind<'a>(
        &'a self,
        _: CallContext,
        _: Option<&'a ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(Self(self.0.clone())))
    }
}

impl<F> Plugin for TestModel<F>
where
    F: Fn(AdapterCall) -> ChunkStream + Clone + Send + Sync + 'static,
{
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        LlmRuntimeService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> io::Result<()> {
        context
            .provide(Arc::new(LlmRuntimeService::new(Self(self.0.clone()))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct AgentModelBackend<F>(Mutex<Option<F>>);

impl<F> PreparedCallBackend for AgentModelBackend<F>
where
    F: FnOnce(AdapterCall) -> ChunkStream + Send + 'static,
{
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        let dispatch = self.0.lock().unwrap().take().expect("one model dispatch");
        dispatch(input)
    }

    fn complete(&self, _: AdapterCall) -> PreparedCompletion<'_> {
        panic!("the agent loop must consume the model stream")
    }
}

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
                AgentModelBackend(Mutex::new(Some(dispatch))),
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
        message_id: None,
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
