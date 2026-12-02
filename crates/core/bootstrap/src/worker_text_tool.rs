//! 单一签名原生 Worker 文本能力的授权和调用适配。

use crate::{
    observability::component::{Component, observe, tool_outcome},
    text_tool_wire::call_envelope,
    worker_route::{VerifiedWorkerRoute, cancelled, category},
    worker_stateful::StatefulToolContext,
};
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{
    ApprovalCapability, Budget, KernelTextGateway, TextOperation, TextToolCall, TextToolOutcome,
};
use codeagent_plugin_extension_management::CapabilityDecl;
use core_contracts::{ApprovalId, CallContext, ErrorCategory};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

#[derive(Clone)]
pub struct VerifiedWorkerTextTool {
    operation: TextOperation,
    route: VerifiedWorkerRoute,
    streaming: bool,
    stateful: Option<StatefulToolContext>,
}

impl VerifiedWorkerTextTool {
    pub(crate) fn new(operation: TextOperation, route: VerifiedWorkerRoute) -> Self {
        Self {
            operation,
            route,
            streaming: false,
            stateful: None,
        }
    }

    pub(crate) fn with_streaming(mut self, enabled: bool) -> Self {
        self.streaming = enabled;
        self
    }

    pub(crate) fn with_stateful_context(mut self, stateful: Option<StatefulToolContext>) -> Self {
        self.stateful = stateful;
        self
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        if let Some(state) = &self.stateful {
            let mut hash = Sha256::new();
            hash.update(b"codeagent.worker-text.stateful.v1\0");
            hash.update(self.route.identity.config_digest);
            // 回滚同一包也会建立新代，旧 Turn 与旧调用回执不得跨代复用。
            hash.update(state.activation_revision.to_be_bytes());
            return hash.finalize().into();
        }
        tool_fingerprint(self.route.identity.config_digest, self.streaming)
    }

    pub fn operation(&self) -> TextOperation {
        self.operation
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.route.is_ready()
    }

    pub(crate) fn has_leases(&self) -> bool {
        self.route.has_leases()
    }

    async fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        mut context: CallContext,
        turn_version: Option<i64>,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        if approval.is_some() {
            return Ok(TextToolOutcome::Denied);
        }
        match self.route.validate(&context) {
            Err(ErrorCategory::PermissionDenied) => return Ok(TextToolOutcome::Denied),
            result => result?,
        }
        if let Some(state) = &self.stateful {
            let version = turn_version.ok_or(ErrorCategory::PermissionDenied)?;
            // 调度请求标识会随重试变化，状态回执使用同一持久 Turn 与同一工具调用标识。
            context.idempotency_key = context.turn_id.as_ref().map(|turn| turn.as_str().into());
            let request = call_envelope(call, &context, name(self.operation))?;
            return state
                .invoke(&self.route, request, context, version)
                .await
                .map(TextToolOutcome::Completed);
        }
        let request = call_envelope(call, &context, name(self.operation))?;
        let deadline = Instant::from_std(context.deadline);
        let output = if self.streaming {
            self.route
                .remote
                .invoke_stream(request, deadline, cancelled(&context))
                .await
        } else {
            self.route
                .remote
                .invoke(request, deadline, cancelled(&context))
                .await
        };
        output.map(TextToolOutcome::Completed).map_err(category)
    }
}

fn tool_fingerprint(package_digest: [u8; 32], streaming: bool) -> [u8; 32] {
    if !streaming {
        return package_digest;
    }
    // 旧一元配置指纹保持不变。切换调用模式不能在重启后复用原 Turn 的工具绑定。
    let mut hash = Sha256::new();
    hash.update(b"codeagent.worker-text.stream.v1\0");
    hash.update(package_digest);
    hash.finalize().into()
}

pub(crate) fn capability(operation: TextOperation) -> CapabilityDecl {
    CapabilityDecl {
        capability_type: "tool".into(),
        name: name(operation).into(),
        service_version: 1,
    }
}

fn name(operation: TextOperation) -> &'static str {
    match operation {
        TextOperation::Uppercase => "uppercase",
        TextOperation::CountCharacters => "count_characters",
        TextOperation::SaveArtifact => unreachable!("non-read-only Worker route"),
    }
}

pub struct WorkerTextGateway<G> {
    fallback: G,
    worker: Option<VerifiedWorkerTextTool>,
}

impl<G> WorkerTextGateway<G> {
    pub fn new(fallback: G, worker: Option<VerifiedWorkerTextTool>) -> Self {
        Self { fallback, worker }
    }

    fn tool_for(&self, call: &TextToolCall) -> Option<&VerifiedWorkerTextTool> {
        self.worker
            .as_ref()
            .filter(|tool| tool.operation == call.operation)
    }
}

impl<G: KernelTextGateway> KernelTextGateway for WorkerTextGateway<G> {
    fn approval_capability(
        &self,
        call: &TextToolCall,
        context: &CallContext,
    ) -> Option<ApprovalCapability> {
        if self.tool_for(call).is_some() {
            return None;
        }
        self.fallback.approval_capability(call, context)
    }

    async fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        if let Some(tool) = self.tool_for(call) {
            return observe(
                Component::WorkerTool,
                tool.invoke(call, approval, context, None),
                tool_outcome,
            )
            .await;
        }
        self.fallback.invoke(call, approval, context).await
    }

    async fn invoke_for_turn(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        version: i64,
        budget: Budget,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        if let Some(tool) = self.tool_for(call) {
            return observe(
                Component::WorkerTool,
                tool.invoke(call, approval, context, Some(version)),
                tool_outcome,
            )
            .await;
        }
        self.fallback
            .invoke_for_turn(call, approval, context, version, budget)
            .await
    }
}

#[cfg(test)]
#[path = "../tests/unit/worker_text_tool/tests.rs"]
mod tests;
