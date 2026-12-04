//! 组件观测限制为受控操作类型和结果，不读取调用输入与响应。

use super::{TARGET, provider_metrics::StreamSample};
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    KernelModelProvider, KernelModelRequest, ModelFailure, ModelReply, TextProviderIdentity,
    TextToolOutcome,
};
use core_contracts::{CallContext, ErrorCategory, ModelChunk, ModelChunkStream};
use futures_util::StreamExt;
use tracing::Instrument;

#[derive(Clone, Copy)]
pub(crate) enum Component {
    Model,
    WorkerMemory,
    WorkerTool,
    WasiTool,
    WasiMemory,
}

pub(crate) fn component_span(component: Component) -> tracing::Span {
    let component = match component {
        Component::Model => "model",
        Component::WorkerMemory => "worker_memory",
        Component::WorkerTool => "worker_tool",
        Component::WasiTool => "wasi_tool",
        Component::WasiMemory => "wasi_memory",
    };
    tracing::info_span!(
        target: TARGET,
        "component.call",
        component,
        outcome = tracing::field::Empty
    )
}

pub(crate) async fn observe<T>(
    component: Component,
    operation: impl Future<Output = T>,
    outcome: impl FnOnce(&T) -> &'static str,
) -> T {
    let span = component_span(component);
    async move {
        let result = operation.await;
        tracing::Span::current().record("outcome", outcome(&result));
        result
    }
    .instrument(span)
    .await
}

pub(crate) fn tool_outcome(outcome: &Result<TextToolOutcome, ErrorCategory>) -> &'static str {
    match outcome {
        Ok(TextToolOutcome::Completed(_)) => "completed",
        Ok(TextToolOutcome::Denied) => "permission_denied",
        Ok(TextToolOutcome::ApprovalRequired(_)) => "approval_required",
        Err(category) => category.code(),
    }
}

/// 保留 Provider 的能力、装配身份与实测回执，只给真正的模型调用附加子 span。
pub(crate) struct ObservedProvider<'a, P>(pub(crate) &'a P);

impl<P: KernelModelProvider> KernelModelProvider for ObservedProvider<'_, P> {
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.0.preflight(request, context)
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.0.text_provider_identity()
    }

    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.0.approval_provider_identity()
    }

    fn pins_dispatch_configuration(&self) -> bool {
        self.0.pins_dispatch_configuration()
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        mut context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        let sample = StreamSample::start(&mut context);
        let result = observe(
            Component::Model,
            self.0.complete(request, context),
            |result| match result {
                Ok(_) => "completed",
                Err(failure) => failure.category.code(),
            },
        )
        .await;
        if let (Some(sample), Ok(reply)) = (sample, &result) {
            sample.complete(reply.usage.output_tokens);
        }
        result
    }
}

pub(crate) fn observe_model_stream(mut stream: ModelChunkStream<'_>) -> ModelChunkStream<'_> {
    Box::pin(async_stream::stream! {
        let span = component_span(Component::Model);
        let mut sample = StreamSample::new();
        while let Some(chunk) = stream.next().instrument(span.clone()).await {
            match &chunk {
                ModelChunk::TextDelta { text, .. } => {
                    if let Some(sample) = &sample {
                        sample.observe_token(text);
                    }
                }
                ModelChunk::Finish(Ok(reply)) => {
                    span.record("outcome", "completed");
                    if let Some(sample) = sample.take() {
                        sample.complete(reply.usage.output_tokens);
                    }
                }
                ModelChunk::Finish(Err(failure)) => {
                    span.record("outcome", failure.category.code());
                }
                _ => {}
            }
            let finished = matches!(chunk, ModelChunk::Finish(_));
            yield chunk;
            if finished {
                return;
            }
        }
    })
}
