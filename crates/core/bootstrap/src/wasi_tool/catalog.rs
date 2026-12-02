//! 将启动器的明确授权编译成共享宿主的只读能力目录。

use super::{TextOperation, VerifiedWasiTextTool, WasiProbeOutcome, WasiTextBinding};
use crate::{plugin_inventory::WasiDispatchFence, service::critical_policy::PolicyService};
use codeagent_plugin_extension_management::VerifiedPluginPackage;
use codeagent_plugin_sandbox_isolation::wasm_host::{
    ResourceKind, WasiHostService, WasiRuntimeHealth, WasmHost,
};
use sha2::{Digest, Sha256};
use std::{io, sync::Weak};

#[derive(Clone, Default)]
pub struct WasiTextCatalog {
    tools: Vec<VerifiedWasiTextTool>,
}

impl WasiTextCatalog {
    pub(crate) fn from_package(
        host: &WasmHost,
        operations: &[TextOperation],
        package: &VerifiedPluginPackage,
        fence: &WasiDispatchFence,
        policy: &Weak<PolicyService>,
    ) -> io::Result<Self> {
        let manifest = &package.plugin().manifest;
        let mut catalog = Self::default();
        for &operation in operations {
            let binding = WasiTextBinding {
                operation,
                plugin_id: manifest.plugin_id.clone(),
                version: manifest.plugin_version.clone(),
            };
            catalog.tools.push(VerifiedWasiTextTool::from_package(
                host,
                &binding,
                package,
                fence.clone(),
                policy.clone(),
            )?);
        }
        catalog.sort();
        Ok(catalog)
    }

    fn sort(&mut self) {
        self.tools.sort_by(|left, right| {
            left.component
                .capability()
                .name
                .cmp(&right.component.capability().name)
        });
    }

    pub(crate) fn append(&mut self, other: &Self) {
        self.tools.extend(other.tools.iter().cloned());
        self.sort();
    }

    pub(crate) fn operations(&self) -> impl Iterator<Item = TextOperation> + '_ {
        self.tools.iter().map(|tool| tool.operation)
    }

    pub(crate) fn exhausted_resource(&self) -> Option<ResourceKind> {
        self.tools
            .iter()
            .find_map(|tool| tool.component.exhausted_resource())
    }

    pub(crate) fn package_health(&self) -> Option<&WasiRuntimeHealth> {
        self.tools.first()?.component.runtime_health()
    }

    pub(crate) fn policy_active(&self) -> bool {
        self.tools
            .iter()
            .all(|tool| super::invocation::policy_active(&tool.policy))
    }

    pub(crate) async fn probe(&self, context: &core_contracts::CallContext) -> WasiProbeOutcome {
        for tool in &self.tools {
            let call = codeagent_plugin_agent_runtime_v2::v1::agent_loop::TextToolCall {
                call_id: "wasi-readiness".into(),
                operation: tool.operation,
                text: "probe".into(),
            };
            let outcome = tool.probe(&call, context.clone()).await;
            if outcome != WasiProbeOutcome::Healthy {
                return outcome;
            }
        }
        WasiProbeOutcome::Healthy
    }

    pub(crate) fn load(
        bindings: &[WasiTextBinding],
        policy: &Weak<PolicyService>,
        wasi_host: &WasiHostService,
        read_verified: impl Fn(
            &WasiTextBinding,
        ) -> io::Result<(VerifiedPluginPackage, WasiDispatchFence)>,
    ) -> io::Result<Self> {
        if bindings.is_empty() {
            return Ok(Self::default());
        }
        for (index, binding) in bindings.iter().enumerate() {
            let prior = &bindings[..index];
            if prior
                .iter()
                .any(|route| route.operation() == binding.operation())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "duplicate WASI text operation",
                ));
            }
            // 同一 Turn 内的不同能力不能让同一插件 ID 使用不同版本。
            if prior.iter().any(|route| {
                route.plugin_id() == binding.plugin_id() && route.version() != binding.version()
            }) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "conflicting versions for one WASI plugin",
                ));
            }
        }
        let host = wasi_host
            .new_host()
            .map_err(|_| io::Error::other("WASI host is unavailable"))?;
        let mut catalog = Self {
            tools: Vec::with_capacity(bindings.len()),
        };
        for binding in bindings {
            let (package, fence) = read_verified(binding)?;
            catalog.tools.push(VerifiedWasiTextTool::from_package(
                &host,
                binding,
                &package,
                fence,
                policy.clone(),
            )?);
        }
        // 参数顺序与配置等价性无关。多个能力共用宿主，并按完整包摘要共享包内预算。
        catalog.sort();
        Ok(catalog)
    }

    pub fn fingerprint(&self) -> Option<[u8; 32]> {
        match self.tools.as_slice() {
            [] => None,
            [only] => Some(only.package_digest),
            many => {
                let mut digest = Sha256::new();
                digest.update(b"codeagent.wasi-text-catalog.v1\0");
                for tool in many {
                    digest.update(tool.component.capability().name.as_bytes());
                    digest.update(b"\0");
                    digest.update(tool.package_digest);
                }
                Some(digest.finalize().into())
            }
        }
    }

    pub(super) fn tool_for(&self, operation: TextOperation) -> Option<&VerifiedWasiTextTool> {
        self.tools.iter().find(|tool| tool.operation == operation)
    }
}
