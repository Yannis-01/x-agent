//! 签名 WASI 记忆组件只选择或重排可信检索提供的候选项。

use crate::{
    memory_ranker,
    plugin_inventory::WasiDispatchFence,
    service::critical_policy::PolicyService,
    text_tool_wire::completed_output,
    wasi_tool::invocation::{self, WasiCallError, WasiCallKind},
};
use codeagent_plugin_extension_management::{HostCompatibility, VerifiedPluginPackage};
use codeagent_plugin_sandbox_isolation::wasm_host::{
    ResourceKind, VerifiedWasiComponent, WasiProfile, WasiRuntimeHealth, WasmHost,
};
use core_contracts::{CallContext, ErrorCategory};
use external_wire::worker::InvokeRequest;
use prost::Message;
use std::{io, sync::Weak};

pub struct WasiMemoryBinding {
    plugin_id: String,
    version: String,
}

impl WasiMemoryBinding {
    pub fn parse(value: &str) -> io::Result<Self> {
        let (plugin_id, version) = crate::wasi_tool::parse_package_pin(value).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a WASI memory plugin ID@version",
            )
        })?;
        Ok(Self {
            plugin_id: plugin_id.to_owned(),
            version: version.to_owned(),
        })
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn version(&self) -> &str {
        &self.version
    }
}

pub(crate) struct WasiMemory {
    component: VerifiedWasiComponent,
    package_digest: [u8; 32],
    fence: WasiDispatchFence,
    policy: Weak<PolicyService>,
}

impl WasiMemory {
    pub(crate) fn load_with_host(
        host: &WasmHost,
        package: &VerifiedPluginPackage,
        fence: WasiDispatchFence,
        policy: Weak<PolicyService>,
    ) -> io::Result<Self> {
        let component = host
            .load_verified_component(
                package,
                &HostCompatibility::default(),
                &memory_ranker::capability(),
                WasiProfile::EmptyEnvironment,
            )
            .map_err(|_| io::Error::other("configured WASI memory package failed validation"))?;
        let mut package_digest = [0; 32];
        hex::decode_to_slice(package.package_sha256(), &mut package_digest)
            .map_err(|_| io::Error::other("invalid WASI memory package digest"))?;
        Ok(Self {
            component,
            package_digest,
            fence,
            policy,
        })
    }

    pub(crate) fn package_digest(&self) -> [u8; 32] {
        self.package_digest
    }

    pub(crate) fn exhausted_resource(&self) -> Option<ResourceKind> {
        self.component.exhausted_resource()
    }

    pub(crate) fn package_health(&self) -> Option<&WasiRuntimeHealth> {
        self.component.runtime_health()
    }

    pub(crate) fn policy_active(&self) -> bool {
        invocation::policy_active(&self.policy)
    }

    pub(crate) fn plugin_id(&self) -> &str {
        &self.component.identity().plugin_id
    }

    pub(crate) fn rank(
        &self,
        context: &CallContext,
        request: InvokeRequest,
        count: usize,
        kind: WasiCallKind,
    ) -> Result<Vec<usize>, WasiCallError> {
        invocation::invoke(
            &self.component,
            &self.fence,
            &self.policy,
            context,
            kind,
            &request.encode_to_vec(),
            |output| {
                let output = completed_output(&request.request_id, output)?;
                memory_ranker::indices(&output, count).ok_or(ErrorCategory::Unavailable)
            },
        )
    }
}
