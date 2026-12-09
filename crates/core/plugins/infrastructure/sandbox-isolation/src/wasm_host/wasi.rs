//! 同一受限 Store 内运行 WASI P2 版本化组件能力。

use crate::wasm_host::{
    HostError, ResourceKind, WasiProbeExecution, WasiRuntimeHealth, WasmHost, WasmLimits,
    host::{InvocationFence, Runtime, invocation_error},
    limits::StoreResources,
    package::{PackageBudget, restrict},
};
use agent_plugin_package::HostCompatibility;
use core_contracts::CancellationToken;
use plugin_framework_contracts::plugin_management::{
    CapabilityDecl, PermissionSet, PluginIdentity, RuntimeKind, StateMigration,
};
use std::{sync::Arc, time::Instant};
use wasmtime::{
    Engine, Store,
    component::{
        Component, InstancePre, Linker, ResourceTable,
        types::{ComponentItem, Type},
    },
};
use wasmtime_wasi::{
    WasiCtx, WasiCtxView, WasiView,
    cli::{WasiCli, WasiCliView},
};

const LOGICAL_PROTOCOL: &str = "codeagent.v1.worker";
const ABI_EXPORT: &str = "codeagent-invoke-v1";
const ENVIRONMENT_INTERFACE: &str = "wasi:cli/environment@0.2.0";
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// 由可信应用装配明确选择的 WASI 能力配置。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WasiProfile {
    /// 仅可查询为空的参数、环境变量和当前目录，不继承宿主资源。
    EmptyEnvironment,
}

/// 完整签名包、实例预算和一个明确能力的绑定。
pub struct VerifiedWasiComponent {
    identity: PluginIdentity,
    capability: CapabilityDecl,
    runtime: Arc<Runtime>,
    instance: InstancePre<ComponentStore>,
    limits: WasmLimits,
    budget: Arc<PackageBudget>,
}

struct ComponentStore {
    resources: StoreResources,
    ctx: WasiCtx,
    table: ResourceTable,
}

impl WasiView for ComponentStore {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

impl WasmHost {
    /// 仅加载已验签工件，协议与隔离配置固定，不接受来宾提供的宿主权限。
    pub fn load_verified_component(
        &self,
        package: &dyn plugin_framework_contracts::plugin_management::PackageView,
        compatibility: &HostCompatibility,
        capability: &CapabilityDecl,
        profile: WasiProfile,
    ) -> Result<VerifiedWasiComponent, HostError> {
        let package = agent_plugin_package::VerifiedPluginPackage::from_view(package)
            .ok_or(HostError::UnverifiedPackage)?;
        let _generation = self.runtime.enter_generation()?;
        let manifest = &package.plugin().manifest;
        let (name, bytes) = package.artifact();
        if name != "plugin.wasm"
            || manifest.runtime_kind != RuntimeKind::Wasm
            || manifest.protocol_version != LOGICAL_PROTOCOL
        {
            return Err(HostError::PackageRuntimeMismatch);
        }
        compatibility.check(manifest)?;
        if !manifest.capabilities.contains(capability) {
            return Err(HostError::PackageCapabilityMismatch);
        }
        if manifest.permissions != PermissionSet::default()
            || !manifest.required_services.is_empty()
            || manifest.state_migration != StateMigration::None
        {
            return Err(HostError::PackagePermissionsDenied);
        }
        let limits = restrict(self.limits(), &manifest.resources)?;
        if bytes.len() > limits.max_module_bytes {
            return Err(HostError::ResourceExhausted(ResourceKind::ModuleBytes));
        }

        let engine = &self.runtime.engine;
        let component = Component::from_binary(engine, bytes)
            .map_err(|error| HostError::InvalidModule(error.to_string()))?;
        let resources = component
            .resources_required()
            .ok_or(HostError::ImportsDenied)?;
        StoreResources::check_module(resources)?;
        validate_export(&component, engine)?;
        let linker = linker(&component, engine, profile)?;
        let instance = linker
            .instantiate_pre(&component)
            .map_err(|_| HostError::ImportsDenied)?;
        let identity = PluginIdentity::new(&manifest.plugin_id, &manifest.plugin_version);
        let budget = self
            .package_budgets
            .get_wasi(&identity, package.package_sha256())?;
        Ok(VerifiedWasiComponent {
            identity,
            capability: capability.clone(),
            runtime: Arc::clone(&self.runtime),
            instance,
            limits,
            budget,
        })
    }
}

fn validate_export(component: &Component, engine: &Engine) -> Result<(), HostError> {
    fn is_bytes(mut types: impl Iterator<Item = Type>) -> bool {
        matches!(types.next(), Some(Type::List(list)) if matches!(list.ty(), Type::U8))
            && types.next().is_none()
    }
    if let Some(ComponentItem::ComponentFunc(function)) = component
        .component_type()
        .get_export(engine, ABI_EXPORT)
        .map(|item| item.ty)
        && !function.async_()
        && is_bytes(function.params().map(|(_, ty)| ty))
        && is_bytes(function.results())
    {
        return Ok(());
    }
    Err(HostError::ExportMismatch(
        "expected codeagent-invoke-v1(list<u8>) -> list<u8>".into(),
    ))
}

fn linker(
    component: &Component,
    engine: &Engine,
    profile: WasiProfile,
) -> Result<Linker<ComponentStore>, HostError> {
    let mut linker = Linker::new(engine);
    match profile {
        WasiProfile::EmptyEnvironment => {
            if component
                .component_type()
                .imports(engine)
                .any(|(name, _)| name != ENVIRONMENT_INTERFACE)
            {
                return Err(HostError::ImportsDenied);
            }
            // 单接口绑定，避免将官方 WASI 全量注册带入生产权限面。
            wasmtime_wasi::p2::bindings::cli::environment::add_to_linker::<_, WasiCli>(
                &mut linker,
                ComponentStore::cli,
            )
            .map_err(|error| HostError::Engine(error.to_string()))?;
        }
    }
    Ok(linker)
}

impl VerifiedWasiComponent {
    pub fn identity(&self) -> &PluginIdentity {
        &self.identity
    }

    pub fn capability(&self) -> &CapabilityDecl {
        &self.capability
    }

    /// 返回同一验签包首次封存的原因，读取不占用调用额度。
    pub fn exhausted_resource(&self) -> Option<ResourceKind> {
        self.budget.exhausted_resource()
    }

    /// 同一宿主重装已有精确包或绑定另一能力时，仍返回同一健康窗口。
    pub fn runtime_health(&self) -> Option<&WasiRuntimeHealth> {
        self.budget.wasi_health()
    }

    /// 同步 CPU 调用，由应用在阻塞执行器中运行。
    pub fn invoke(
        &self,
        input: &[u8],
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<Vec<u8>, HostError> {
        self.invoke_fenced(input, deadline, cancellation, None, None)
    }

    /// 签名包撤销中止当前组件调用，原调用方的取消标记保持独立。
    pub fn invoke_with_package_cancellation(
        &self,
        input: &[u8],
        deadline: Instant,
        cancellation: &CancellationToken,
        package_cancellation: &CancellationToken,
    ) -> Result<Vec<u8>, HostError> {
        self.invoke_fenced(
            input,
            deadline,
            cancellation,
            Some(package_cancellation),
            None,
        )
    }

    /// 合成请求使用与业务调用相同的隔离，仅额外记录何时进入来宾执行阶段。
    pub fn invoke_probe(
        &self,
        input: &[u8],
        deadline: Instant,
        cancellation: &CancellationToken,
        package_cancellation: &CancellationToken,
        execution: &WasiProbeExecution,
    ) -> Result<Vec<u8>, HostError> {
        self.invoke_fenced(
            input,
            deadline,
            cancellation,
            Some(package_cancellation),
            Some(execution),
        )
    }

    fn invoke_fenced(
        &self,
        input: &[u8],
        deadline: Instant,
        cancellation: &CancellationToken,
        package_cancellation: Option<&CancellationToken>,
        probe: Option<&WasiProbeExecution>,
    ) -> Result<Vec<u8>, HostError> {
        if input.len() > MAX_MESSAGE_BYTES {
            return Err(HostError::ResourceExhausted(ResourceKind::MessageBytes));
        }
        self.runtime.with_store(
            self.limits,
            Some(&self.budget),
            InvocationFence {
                deadline: Some(deadline),
                cancellation: Some(cancellation.clone()),
                package_cancellation: package_cancellation.cloned(),
                probe: probe.cloned(),
            },
            ComponentStore {
                resources: StoreResources::for_component(self.limits.max_memory_bytes),
                ctx: WasiCtx::builder().build(),
                table: ResourceTable::new(),
            },
            |state| &mut state.resources,
            |store, deadline| {
                // 在 Canonical ABI 拷贝前执行字节预算。Vec 在组件 post-return
                // 回收或重用来宾缓冲区之前持有独立结果。
                store.set_hostcall_fuel(MAX_MESSAGE_BYTES);
                if probe.is_some_and(|probe| !probe.begin(deadline)) {
                    return Err(HostError::Cancelled);
                }
                let output = self.call_guest(store, input);
                if let Some(probe) = probe {
                    probe.finish(deadline);
                }
                output
            },
        )
    }

    fn call_guest(
        &self,
        store: &mut Store<ComponentStore>,
        input: &[u8],
    ) -> Result<Vec<u8>, HostError> {
        let instance = self
            .instance
            .instantiate(&mut *store)
            .map_err(|error| invocation_error(error, &store.data().resources))?;
        let function = instance
            .get_typed_func::<(&[u8],), (Vec<u8>,)>(&mut *store, ABI_EXPORT)
            .map_err(|error| HostError::ExportMismatch(error.to_string()))?;
        let (output,) = function
            .call(&mut *store, (input,))
            .map_err(|error| invocation_error(error, &store.data().resources))?;
        if output.len() > MAX_MESSAGE_BYTES {
            return Err(HostError::ResourceExhausted(ResourceKind::MessageBytes));
        }
        Ok(output)
    }
}
