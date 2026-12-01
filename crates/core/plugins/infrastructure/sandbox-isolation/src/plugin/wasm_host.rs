//! WASI Host 发布带代次取消与排空约束的真实 Wasmtime 实例。

use crate::wasm_host::{HostError, WasmHost, WasmLimits, clock::EpochClock};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex, PoisonError, Weak},
};
use tokio::sync::Notify;

pub struct WasiHostPlugin;

pub struct WasiHostService {
    limits: WasmLimits,
    generation: Arc<WasiGeneration>,
}

impl Service for WasiHostService {
    const NAME: &'static str = "codeagent.wasi-host";
}

impl WasiHostService {
    pub fn is_available(&self) -> bool {
        self.generation.is_available()
    }

    /// 不同候选仍有独立的预算和健康配置，所有调用受当前 Fiber 代次控制。
    pub fn new_host(&self) -> Result<WasmHost, HostError> {
        let _active = self.generation.enter()?;
        WasmHost::for_generation(self.limits, Some(Arc::clone(&self.generation)))
    }
}

impl Plugin for WasiHostPlugin {
    type Config = WasmLimits;
    type Input = WasmLimits;
    type PrepareError = HostError;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        WasiHostService::NAME
    }

    fn prepare(&self, limits: WasmLimits) -> Result<WasmLimits, HostError> {
        limits.validate()?;
        Ok(limits)
    }

    fn inject(&self, _: &WasmLimits) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, limits: &WasmLimits) -> Result<(), io::Error> {
        let generation = Arc::new(WasiGeneration {
            cancellation: ctx.cancellation(),
            active: Mutex::new(0),
            clocks: Mutex::default(),
            idle: Notify::new(),
        });
        let owned = Arc::clone(&generation);
        ctx.defer("effect", move || async move {
            owned.drain().await;
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(WasiHostService {
            limits: *limits,
            generation,
        }))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

pub(crate) struct WasiGeneration {
    cancellation: GenerationCancellation,
    active: Mutex<usize>,
    clocks: Mutex<Vec<Weak<EpochClock>>>,
    idle: Notify,
}

impl WasiGeneration {
    pub(crate) fn is_available(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    pub(crate) fn enter(&self) -> Result<GenerationLease<'_>, HostError> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.is_available() {
            return Err(HostError::Cancelled);
        }
        *active += 1;
        Ok(GenerationLease(self))
    }

    pub(crate) fn add_clock(&self, clock: &Arc<EpochClock>) {
        let mut clocks = self.clocks.lock().unwrap_or_else(PoisonError::into_inner);
        clocks.retain(|clock| clock.strong_count() != 0);
        clocks.push(Arc::downgrade(clock));
    }

    async fn drain(&self) {
        loop {
            // 清理是此代次唯一等待者。notify_one 存储许可，避免读取计数与等待间漏通知。
            if *self.active.lock().unwrap_or_else(PoisonError::into_inner) == 0 {
                break;
            }
            self.idle.notified().await;
        }
        // 已完成的调用不再需要 epoch 时钟，旧模块引用无需拖延线程回收。
        let clocks = {
            let mut clocks = self.clocks.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *clocks)
        };
        for clock in clocks.into_iter().filter_map(|clock| clock.upgrade()) {
            clock.stop();
        }
    }
}

pub(crate) struct GenerationLease<'a>(&'a WasiGeneration);

impl Drop for GenerationLease<'_> {
    fn drop(&mut self) {
        let mut active = self.0.active.lock().unwrap_or_else(PoisonError::into_inner);
        *active -= 1;
        if *active == 0 {
            self.0.idle.notify_one();
        }
    }
}
