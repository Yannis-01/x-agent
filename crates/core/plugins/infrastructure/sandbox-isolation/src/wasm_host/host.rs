//! 模块审查、实例创建和纯计算调用。

use crate::wasm_host::{
    HostError, ResourceKind, WasiProbeExecution, WasmLimits,
    clock::EpochClock,
    limits::StoreResources,
    package::{PackageBudget, PackageBudgets},
    plugin::{GenerationLease, WasiGeneration},
};
use core_contracts::CancellationToken;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};
use wasmtime::{
    Config, Engine, ExternType, Instance, Module, Store, Trap, UpdateDeadline, ValType,
};

#[cfg(test)]
#[path = "../../tests/unit/wasm_host/host.rs"]
mod tests;

pub(super) struct Runtime {
    pub(super) engine: Engine,
    limits: WasmLimits,
    active_invocations: Arc<AtomicUsize>,
    clock: Arc<EpochClock>,
    generation: Option<Arc<WasiGeneration>>,
}

pub struct WasmHost {
    pub(super) runtime: Arc<Runtime>,
    pub(super) package_budgets: PackageBudgets,
}

/// 只保留已经验证的 Wasm 模块和宿主配置。每次调用使用全新的 Store。
pub struct WasmPlugin {
    runtime: Arc<Runtime>,
    pub(super) module: Module,
    invocation_limits: WasmLimits,
    package_budget: Option<Arc<PackageBudget>>,
}

impl WasmHost {
    pub fn new(limits: WasmLimits) -> Result<Self, HostError> {
        Self::for_generation(limits, None)
    }

    pub(crate) fn for_generation(
        limits: WasmLimits,
        generation: Option<Arc<WasiGeneration>>,
    ) -> Result<Self, HostError> {
        limits.validate()?;
        let mut config = Config::new();
        config
            .consume_fuel(true)
            .epoch_interruption(true)
            .wasm_component_model(true);
        let engine = Engine::new(&config).map_err(|error| HostError::Engine(error.to_string()))?;
        let active_invocations = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(
            EpochClock::start(engine.clone(), Arc::clone(&active_invocations))
                .map_err(|error| HostError::Engine(error.to_string()))?,
        );
        if let Some(generation) = &generation {
            generation.add_clock(&clock);
        }
        Ok(Self {
            runtime: Arc::new(Runtime {
                engine,
                limits,
                active_invocations,
                clock,
                generation,
            }),
            package_budgets: PackageBudgets::default(),
        })
    }

    pub(super) fn limits(&self) -> WasmLimits {
        self.runtime.limits
    }

    /// 仅加载 Wasm 二进制模块，不接受预编译的本机代码。
    /// 此入口由调用方负责建立信任。外部插件包使用 `load_verified_package`。
    pub fn load(&self, bytes: &[u8]) -> Result<WasmPlugin, HostError> {
        let _generation = self.runtime.enter_generation()?;
        if bytes.len() > self.runtime.limits.max_module_bytes {
            return Err(HostError::ResourceExhausted(ResourceKind::ModuleBytes));
        }
        let module = Module::from_binary(&self.runtime.engine, bytes)
            .map_err(|error| HostError::InvalidModule(error.to_string()))?;
        // 这里没有 Linker，也不注册任何宿主函数或 WASI 预打开句柄。
        if module.imports().next().is_some() {
            return Err(HostError::ImportsDenied);
        }
        StoreResources::check_module(module.resources_required())?;
        Ok(WasmPlugin {
            runtime: Arc::clone(&self.runtime),
            module,
            invocation_limits: self.runtime.limits,
            package_budget: None,
        })
    }
}

impl WasmPlugin {
    pub(super) fn exhausted_resource(&self) -> Option<ResourceKind> {
        self.package_budget
            .as_deref()
            .and_then(PackageBudget::exhausted_resource)
    }

    /// 包声明可以收紧本次调用预算。宿主全局并发额度仍与其他插件共享。
    pub(super) fn restrict(&mut self, limits: WasmLimits, budget: Arc<PackageBudget>) {
        self.invocation_limits = limits;
        self.package_budget = Some(budget);
    }

    /// 校验导出符号后实例化并调用，模块 start 函数也计入本次资源预算。
    pub fn invoke_i64(&self, export: &str, argument: i64) -> Result<i64, HostError> {
        let Some(ExternType::Func(signature)) = self.module.get_export(export) else {
            return Err(HostError::ExportMismatch(
                "expected a function export".into(),
            ));
        };
        if !is_single_i64(signature.params()) || !is_single_i64(signature.results()) {
            return Err(HostError::ExportMismatch("expected (i64) -> i64".into()));
        }

        self.with_instance(|store, instance| {
            let function = instance
                .get_typed_func::<i64, i64>(&mut *store, export)
                .map_err(|error| HostError::ExportMismatch(error.to_string()))?;
            function
                .call(&mut *store, argument)
                .map_err(|error| invocation_error(error, store.data()))
        })
    }

    pub(super) fn with_instance<T>(
        &self,
        invoke: impl FnOnce(&mut Store<StoreResources>, Instance) -> Result<T, HostError>,
    ) -> Result<T, HostError> {
        self.runtime.with_store(
            self.invocation_limits,
            self.package_budget.as_deref(),
            InvocationFence::default(),
            StoreResources::new(self.invocation_limits.max_memory_bytes),
            |resources| resources,
            |store, _| {
                let instance = Instance::new(&mut *store, &self.module, &[])
                    .map_err(|error| invocation_error(error, store.data()))?;
                invoke(store, instance)
            },
        )
    }
}

fn is_single_i64(mut types: impl Iterator<Item = ValType>) -> bool {
    matches!(types.next(), Some(ValType::I64)) && types.next().is_none()
}

impl Runtime {
    pub(super) fn enter_generation(&self) -> Result<Option<GenerationLease<'_>>, HostError> {
        self.generation
            .as_deref()
            .map(WasiGeneration::enter)
            .transpose()
    }

    pub(super) fn with_store<S, T>(
        &self,
        limits: WasmLimits,
        package_budget: Option<&PackageBudget>,
        fence: InvocationFence,
        state: S,
        limiter: fn(&mut S) -> &mut StoreResources,
        invoke: impl FnOnce(&mut Store<S>, Instant) -> Result<T, HostError>,
    ) -> Result<T, HostError>
    where
        S: Send + 'static,
    {
        let _generation = self.enter_generation()?;
        let local_deadline = Instant::now()
            .checked_add(limits.invocation_timeout)
            .ok_or(HostError::InvalidLimits)?;
        // 限时来源在执行前固定。调度延迟导致外层期限随后也到达时，仍保留原超限来源。
        let local_limit = fence.deadline.is_none_or(|outer| local_deadline < outer);
        let deadline = fence
            .deadline
            .map_or(local_deadline, |outer| local_deadline.min(outer));
        fence.check(deadline)?;
        let require_healthy = || {
            if package_budget
                .and_then(PackageBudget::exhausted_resource)
                .is_some()
            {
                return Err(HostError::Unhealthy);
            }
            Ok(())
        };
        require_healthy()?;
        let _permit = self.acquire()?;
        let _package_permit = package_budget
            .map(|budget| acquire_permit(&budget.active, limits.max_concurrent_invocations))
            .transpose()?;
        require_healthy()?;
        let mut store = Store::new(&self.engine, state);
        store.limiter(move |state| limiter(state));
        store
            .set_fuel(limits.fuel)
            .map_err(|error| HostError::Engine(error.to_string()))?;
        store.set_epoch_deadline(1);
        // 每个 Store 以自己的单调时钟检查期限和取消，不改变其他调用的预算。
        let epoch_fence = fence.clone();
        let generation = self.generation.clone();
        store.epoch_deadline_callback(move |_| {
            if generation
                .as_ref()
                .is_some_and(|current| !current.is_available())
                || epoch_fence.check(deadline).is_err()
            {
                return Err(Trap::Interrupt.into());
            }
            Ok(UpdateDeadline::Continue(1))
        });
        let output = fence
            .check(deadline)
            .and_then(|()| invoke(&mut store, deadline));
        // Wasmtime 的 epoch 中断转成通用 trap 后，用代次取消区分关停与真正超限。
        let output = if self
            .generation
            .as_ref()
            .is_some_and(|current| !current.is_available())
        {
            Err(HostError::Cancelled)
        } else {
            fence.check(deadline).and(output)
        };
        if let Some(budget) = package_budget
            && let Err(HostError::ResourceExhausted(resource)) = &output
            && (matches!(
                resource,
                ResourceKind::Fuel
                    | ResourceKind::Memory
                    | ResourceKind::Table
                    | ResourceKind::MessageBytes
            ) || (*resource == ResourceKind::Deadline
                && local_limit
                && fence.probe.as_ref().is_none_or(WasiProbeExecution::expire)))
        {
            budget.seal(*resource);
        }
        output
    }

    fn acquire(&self) -> Result<InvocationPermit<'_>, HostError> {
        let permit = acquire_permit(
            &self.active_invocations,
            self.limits.max_concurrent_invocations,
        )?;
        if permit.was_idle {
            self.clock.wake();
        }
        Ok(permit)
    }
}

#[derive(Clone, Default)]
pub(super) struct InvocationFence {
    pub(super) deadline: Option<Instant>,
    pub(super) cancellation: Option<CancellationToken>,
    pub(super) package_cancellation: Option<CancellationToken>,
    pub(super) probe: Option<WasiProbeExecution>,
}

impl InvocationFence {
    fn check(&self, deadline: Instant) -> Result<(), HostError> {
        if [
            self.cancellation.as_ref(),
            self.package_cancellation.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(CancellationToken::is_cancelled)
        {
            return Err(HostError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(HostError::ResourceExhausted(ResourceKind::Deadline));
        }
        Ok(())
    }
}

fn acquire_permit(active: &AtomicUsize, limit: usize) -> Result<InvocationPermit<'_>, HostError> {
    let previous = active
        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            (count < limit).then(|| count + 1)
        })
        .map_err(|_| HostError::ResourceExhausted(ResourceKind::Concurrency))?;
    Ok(InvocationPermit {
        active,
        was_idle: previous == 0,
    })
}

struct InvocationPermit<'a> {
    active: &'a AtomicUsize,
    was_idle: bool,
}

impl Drop for InvocationPermit<'_> {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn invocation_error(error: wasmtime::Error, store: &StoreResources) -> HostError {
    match (store.denied, error.downcast_ref::<Trap>()) {
        (Some(kind), _) => HostError::ResourceExhausted(kind),
        (None, Some(Trap::OutOfFuel)) => HostError::ResourceExhausted(ResourceKind::Fuel),
        (None, Some(Trap::Interrupt)) => HostError::ResourceExhausted(ResourceKind::Deadline),
        _ => HostError::GuestTrap(error.to_string()),
    }
}
