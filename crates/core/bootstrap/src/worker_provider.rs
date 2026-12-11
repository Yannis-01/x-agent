//! 固定签名 Worker 提供只读完整文本，沿用模型预算与调用观察账本。

use crate::mock_runtime::agent_loop::{
    KernelModelProvider, KernelModelRequest, ModelReply, TextProviderIdentity,
};
use crate::{
    text_tool_wire::read_only_envelope,
    worker_route::{VerifiedWorkerRoute, cancelled, category},
};
use codeagent_plugin_model_providers::worker_model_wire::{decode_reply, encode};
use core_contracts::{
    CallContext, ErrorCategory, ModelAdapter, ModelAdapterIdentity, ModelChunk, ModelChunkStream,
    ModelRef,
};
use core_runtime_services::worker_host::MAX_MODEL_FRAME_BYTES;
use external_wire::worker::InvokeRequest;
use prost::Message;
use tokio::time::Instant;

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
        decode_reply(reply).map_err(Into::into)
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
