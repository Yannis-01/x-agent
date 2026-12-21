//! 应用层将已授权的只读文本能力映射到签名 WASI 组件。

use crate::mock_runtime::agent_loop::{
    ApprovalCapability, Budget, KernelTextGateway, TextOperation, TextToolCall, TextToolOutcome,
};
use codeagent_plugin_extension_management::{
    CapabilityDecl, HostCompatibility, VerifiedPluginPackage,
};
use codeagent_plugin_sandbox_isolation::wasm_host::{
    VerifiedWasiComponent, WasiProbeExecution, WasiProfile, WasmHost,
};
use core_contracts::{ApprovalId, CallContext, ErrorCategory};
use prost::Message;
use std::{
    io,
    sync::{Arc, Weak},
};

mod catalog;
pub(crate) mod invocation;
use crate::{
    observability::component::{Component, observe, tool_outcome},
    plugin_inventory::WasiDispatchFence,
    service::critical_policy::PolicyService,
    text_tool_wire::{call_envelope, parse_result},
};
pub use catalog::WasiTextCatalog;
use invocation::{WasiCallError, WasiCallKind, WasiProbeOutcome};

/// 只能由本机服务启动配置给出，HTTP 与模型响应均不接受插件标识或版本。
pub struct WasiTextBinding {
    operation: TextOperation,
    plugin_id: String,
    version: String,
}

impl WasiTextBinding {
    pub fn parse(value: &str) -> io::Result<Self> {
        let (operation, pin) = value.split_once('=').ok_or_else(invalid_binding)?;
        let operation = match operation {
            "uppercase" => TextOperation::Uppercase,
            "count_characters" => TextOperation::CountCharacters,
            _ => return Err(invalid_binding()),
        };
        let (plugin_id, version) = parse_package_pin(pin).ok_or_else(invalid_binding)?;
        Ok(Self {
            operation,
            plugin_id: plugin_id.to_owned(),
            version: version.to_owned(),
        })
    }

    pub fn operation(&self) -> TextOperation {
        self.operation
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    fn capability(&self) -> CapabilityDecl {
        let name = match self.operation {
            TextOperation::Uppercase => "uppercase",
            TextOperation::CountCharacters => "count_characters",
            TextOperation::SaveArtifact => unreachable!("non-read-only WASI route"),
        };
        CapabilityDecl {
            capability_type: "tool".to_owned(),
            name: name.to_owned(),
            service_version: 1,
        }
    }
}

fn invalid_binding() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected a read-only text capability and exact plugin ID@version",
    )
}

pub(crate) fn parse_package_pin(pin: &str) -> Option<(&str, &str)> {
    let (plugin_id, version) = pin.split_once('@')?;
    [plugin_id, version]
        .into_iter()
        .all(|part| {
            !part.is_empty()
                && part.len() <= 128
                && part.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+')
                })
        })
        .then_some((plugin_id, version))
}

#[derive(Clone)]
struct VerifiedWasiTextTool {
    operation: TextOperation,
    component: Arc<VerifiedWasiComponent>,
    policy: Weak<PolicyService>,
    package_digest: [u8; 32],
    fence: WasiDispatchFence,
}

impl VerifiedWasiTextTool {
    fn from_package(
        host: &WasmHost,
        binding: &WasiTextBinding,
        package: &VerifiedPluginPackage,
        fence: WasiDispatchFence,
        policy: Weak<PolicyService>,
    ) -> io::Result<Self> {
        let manifest = &package.plugin().manifest;
        let capability = binding.capability();
        if manifest.plugin_id != binding.plugin_id
            || manifest.plugin_version != binding.version
            || !manifest.capabilities.contains(&capability)
        {
            return Err(invalid_binding());
        }
        let component = host
            .load_verified_component(
                package,
                &HostCompatibility::default(),
                &capability,
                WasiProfile::EmptyEnvironment,
            )
            .map_err(|_| io::Error::other("configured WASI package failed validation"))?;
        let mut package_digest = [0; 32];
        hex::decode_to_slice(package.package_sha256(), &mut package_digest)
            .map_err(|_| invalid_binding())?;
        Ok(Self {
            operation: binding.operation,
            component: Arc::new(component),
            policy,
            package_digest,
            fence,
        })
    }

    async fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        let result = self
            .invoke_in(call, approval, context, WasiCallKind::Business)
            .await
            .map_err(WasiCallError::category)?;
        // 结果交付前屏蔽在任务完成后才到达的紧急撤销。
        if matches!(result, TextToolOutcome::Completed(_)) {
            self.fence.check_result()?;
        }
        Ok(result)
    }

    async fn probe(&self, call: &TextToolCall, context: CallContext) -> WasiProbeOutcome {
        let kind = WasiCallKind::Probe(WasiProbeExecution::default());
        match self.invoke_in(call, None, context, kind).await {
            Ok(TextToolOutcome::Completed(_)) => WasiProbeOutcome::Healthy,
            Ok(_) => WasiProbeOutcome::Deferred,
            Err(error) => error.probe_outcome(),
        }
    }

    async fn invoke_in(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        kind: WasiCallKind,
    ) -> Result<TextToolOutcome, WasiCallError> {
        if approval.is_some() {
            return Ok(TextToolOutcome::Denied);
        }
        let request = call_envelope(call, &context, &self.component.capability().name)
            .map_err(WasiCallError::Deferred)?;
        let component = Arc::clone(&self.component);
        let fence = self.fence.clone();
        let policy = self.policy.clone();
        let invocation_context = context.clone();
        let probe = kind.probe_execution().cloned();
        let execute = move || {
            invocation::invoke(
                &component,
                &fence,
                &policy,
                &invocation_context,
                kind,
                &request.encode_to_vec(),
                |output| parse_result(&request.request_id, output),
            )
        };
        match probe {
            None => tokio::task::spawn_blocking(execute)
                .await
                .map_err(|_| WasiCallError::Deferred(ErrorCategory::Unavailable))?,
            Some(probe) => blocking_within(&context, execute).await.ok_or_else(|| {
                WasiCallError::probe_wait_ended(&context, &probe, || {
                    invocation::policy_active(&self.policy)
                })
            })?,
        }
    }
}

/// 在调用上下文时限与取消信号内执行一次阻塞 WASI 调用。
async fn blocking_within<T: Send + 'static>(
    context: &CallContext,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    use std::time::Instant;

    let active =
        |context: &CallContext| !context.is_cancelled() && Instant::now() < context.deadline;
    if !active(context) {
        return None;
    }
    let job_context = context.clone();
    let span = tracing::Span::current();
    let mut job =
        tokio::task::spawn_blocking(move || active(&job_context).then(|| span.in_scope(work)));
    tokio::select! {
        biased;
        () = crate::worker_route::cancelled(context) => {},
        () = tokio::time::sleep_until(context.deadline.into()) => {},
        result = &mut job => return result.ok().flatten().filter(|_| active(context)),
    }
    job.abort();
    None
}

/// 已获授权的只读 WASI 路由与已有可信网关组合。
pub struct WasiTextGateway<G> {
    fallback: G,
    catalog: WasiTextCatalog,
}

impl<G> WasiTextGateway<G> {
    pub fn new(fallback: G, catalog: WasiTextCatalog) -> Self {
        Self { fallback, catalog }
    }

    fn tool_for(&self, call: &TextToolCall) -> Option<&VerifiedWasiTextTool> {
        self.catalog.tool_for(call.operation)
    }
}

impl<G: KernelTextGateway> KernelTextGateway for WasiTextGateway<G> {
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
                Component::WasiTool,
                tool.invoke(call, approval, context),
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
        turn_version: i64,
        budget: Budget,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        if let Some(tool) = self.tool_for(call) {
            return observe(
                Component::WasiTool,
                tool.invoke(call, approval, context),
                tool_outcome,
            )
            .await;
        }
        self.fallback
            .invoke_for_turn(call, approval, context, turn_version, budget)
            .await
    }
}

#[cfg(test)]
#[path = "../tests/unit/wasi_tool/tests.rs"]
mod tests;
