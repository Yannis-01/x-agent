//! 固定签名 Worker 提供只读完整文本，沿用模型预算与调用观察账本。

use crate::{
    text_tool_wire::read_only_envelope,
    worker_route::{VerifiedWorkerRoute, cancelled, category},
};
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    KernelMessage, KernelModelProvider, KernelModelRequest, ModelAction, ModelReply, ModelUsage,
    TextProviderIdentity,
};
use codeagent_plugin_sandbox_isolation::worker_host::remote::{
    MAX_MODEL_FRAME_BYTES, MAX_MODEL_INPUT_BYTES, MeasuredText,
};
use core_contracts::{
    CallContext, ErrorCategory, ModelAdapter, ModelAdapterIdentity, ModelChunk, ModelChunkStream,
    ModelRef,
};
use external_wire::worker::InvokeRequest;
use prost::Message;
use serde::Serialize;
use tokio::time::Instant;

const MAX_CONTEXT_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct VerifiedWorkerProvider {
    route: VerifiedWorkerRoute,
    capability: String,
}

impl VerifiedWorkerProvider {
    pub(crate) fn new(route: VerifiedWorkerRoute, capability: String) -> Self {
        Self { route, capability }
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.route.is_ready()
    }

    pub(crate) fn has_leases(&self) -> bool {
        self.route.has_leases()
    }

    pub(crate) fn model_ref(&self) -> ModelRef {
        ModelRef {
            provider_id: Some(self.route.identity.plugin_id.to_string()),
            model_id: self.capability.clone(),
        }
    }

    fn invocation(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<InvokeRequest, ErrorCategory> {
        self.route.validate(context)?;
        let payload = read_only_envelope(
            encode(request)?,
            context.request_id.as_str(),
            context,
            &self.capability,
        )?;
        if payload.encoded_len() > MAX_MODEL_FRAME_BYTES {
            return Err(ErrorCategory::ResourceExhausted);
        }
        Ok(payload)
    }

    async fn invoke(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, core_contracts::ModelFailure> {
        let request = self.invocation(&request, &context)?;
        let reply = self
            .route
            .remote
            .invoke_measured(
                request,
                Instant::from_std(context.deadline),
                cancelled(&context),
            )
            .await
            .map_err(category)?;
        result(reply).map_err(Into::into)
    }
}

impl ModelAdapter for VerifiedWorkerProvider {
    fn identity(&self) -> ModelAdapterIdentity {
        ModelAdapterIdentity {
            text: self.text_provider_identity(),
            approval: self.approval_provider_identity(),
            pins_dispatch_configuration: self.pins_dispatch_configuration(),
        }
    }

    fn is_active(&self) -> bool {
        self.is_ready()
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        Box::pin(futures_util::stream::once(async move {
            ModelChunk::Finish(self.invoke(request, context).await)
        }))
    }
}

impl KernelModelProvider for VerifiedWorkerProvider {
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.invocation(request, context).map(drop)
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(self.route.identity.clone())
    }

    fn pins_dispatch_configuration(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, core_contracts::ModelFailure> {
        self.invoke(request, context).await
    }
}

#[derive(Serialize)]
struct ModelInput<'a> {
    messages: &'a [KernelMessage],
    remaining_tokens: u64,
    remaining_cost_micros: u64,
}

fn encode(request: &KernelModelRequest<'_>) -> Result<Vec<u8>, ErrorCategory> {
    if request.messages.is_empty()
        || request.messages.iter().any(|message| {
            !matches!(
                message,
                KernelMessage::System(_)
                    | KernelMessage::User(_)
                    | KernelMessage::Assistant(_)
                    | KernelMessage::RetrievedContext(_)
            )
        })
    {
        return Err(ErrorCategory::Validation);
    }
    let context_size = request.messages.iter().fold(0_usize, |bytes, message| {
        bytes.saturating_add(message.text_size())
    });
    if context_size > MAX_CONTEXT_BYTES {
        return Err(ErrorCategory::ResourceExhausted);
    }
    // 使用内核统一消息类型。工件不接收供应商鉴权、工具目录或重试逻辑。
    let encoded = serde_json::to_vec(&ModelInput {
        messages: request.messages,
        remaining_tokens: request.remaining_tokens,
        remaining_cost_micros: request.remaining_cost_micros,
    })
    .map_err(|_| ErrorCategory::Internal)?;
    if encoded.len() > MAX_MODEL_INPUT_BYTES {
        return Err(ErrorCategory::ResourceExhausted);
    }
    Ok(encoded)
}

fn result(reply: MeasuredText) -> Result<ModelReply, ErrorCategory> {
    let usage = reply.usage;
    // 此版本不申请外部权限或费用。无效实测回执由内核保留待结算预算。
    if usage.estimated_cost != 0.0 || usage.cached_tokens > usage.input_tokens {
        return Err(ErrorCategory::Validation);
    }
    Ok(ModelReply {
        // 完整响应始终是终态文本。即使内容包含 JSON，也不解释成工具调用。
        action: ModelAction::Final(reply.text),
        usage: ModelUsage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cached_input_tokens: usage.cached_tokens,
            cost_micros: 0,
        },
    })
}

#[cfg(test)]
#[path = "../tests/unit/worker_provider/tests.rs"]
mod tests;
