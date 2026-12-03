//! 从宿主配置映射到 Wasmtime 每次调用的资源限制。

use plugin_framework_contracts::plugin_management::HostCompatibilityError;
use std::time::{Duration, Instant};
use thiserror::Error;
use wasmtime::{ResourceLimiter, ResourcesRequired};

const MAX_MEMORIES: u32 = 1;
const MAX_TABLES: u32 = 1;
const TABLE_ELEMENTS: usize = 8_192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WasmLimits {
    pub fuel: u64,
    pub max_module_bytes: usize,
    pub max_memory_bytes: usize,
    pub max_concurrent_invocations: usize,
    pub invocation_timeout: Duration,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            fuel: 10_000_000,
            max_module_bytes: 8 * 1024 * 1024,
            max_memory_bytes: 256 * 1024 * 1024,
            max_concurrent_invocations: 4,
            invocation_timeout: Duration::from_secs(60),
        }
    }
}

impl WasmLimits {
    pub(crate) fn validate(self) -> Result<(), HostError> {
        if self.fuel == 0
            || self.max_module_bytes == 0
            || self.max_memory_bytes == 0
            || self.max_concurrent_invocations == 0
            || self.invocation_timeout.is_zero()
            || Instant::now()
                .checked_add(self.invocation_timeout)
                .is_none()
        {
            return Err(HostError::InvalidLimits);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceKind {
    ModuleBytes,
    MessageBytes,
    Memory,
    Table,
    Fuel,
    Deadline,
    Concurrency,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HostError {
    #[error("the package view was not issued by signed archive verification")]
    UnverifiedPackage,
    #[error("WASM resource limits must be positive and fit in the host clock")]
    InvalidLimits,
    #[error("WASM engine initialization failed: {0}")]
    Engine(String),
    #[error("invalid WebAssembly artifact: {0}")]
    InvalidModule(String),
    #[error("WASM module requires imports, which are unavailable")]
    ImportsDenied,
    #[error("WASM export is missing or has an incompatible ABI: {0}")]
    ExportMismatch(String),
    #[error("WASM guest supplied an invalid linear-memory range")]
    InvalidGuestMemory,
    #[error("verified package does not target the selected Wasm runtime and protocol")]
    PackageRuntimeMismatch,
    #[error("verified package does not declare the requested capability")]
    PackageCapabilityMismatch,
    #[error(transparent)]
    PackageIncompatible(#[from] HostCompatibilityError),
    #[error("this plugin version is already bound to a different verified package")]
    PackageVersionConflict,
    #[error("verified package requests permissions unavailable in the WASI profile")]
    PackagePermissionsDenied,
    #[error("the WASM invocation was cancelled")]
    Cancelled,
    #[error("the signed Wasm package is unhealthy")]
    Unhealthy,
    #[error("WASM resource limit exceeded: {0:?}")]
    ResourceExhausted(ResourceKind),
    #[error("WASM guest trapped: {0}")]
    GuestTrap(String),
}

pub(super) struct StoreResources {
    max_memory_bytes: usize,
    max_instances: usize,
    pub(super) denied: Option<ResourceKind>,
}

impl StoreResources {
    pub(super) fn new(max_memory_bytes: usize) -> Self {
        Self {
            max_memory_bytes,
            max_instances: 1,
            denied: None,
        }
    }

    pub(super) fn for_component(max_memory_bytes: usize) -> Self {
        Self {
            max_instances: 8,
            ..Self::new(max_memory_bytes)
        }
    }

    pub(super) fn check_module(required: ResourcesRequired) -> Result<(), HostError> {
        if required.num_memories > MAX_MEMORIES {
            return Err(HostError::ResourceExhausted(ResourceKind::Memory));
        }
        if required.num_tables > MAX_TABLES {
            return Err(HostError::ResourceExhausted(ResourceKind::Table));
        }
        Ok(())
    }

    fn deny(&mut self, kind: ResourceKind) -> wasmtime::Result<bool> {
        // 用 Store 状态保留资源类别，错误分类无需解析 Wasmtime 消息。
        self.denied = Some(kind);
        Err(wasmtime::Error::msg(
            "guest exceeded a host allocation limit",
        ))
    }
}

impl ResourceLimiter for StoreResources {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.max_memory_bytes {
            return self.deny(ResourceKind::Memory);
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > TABLE_ELEMENTS {
            return self.deny(ResourceKind::Table);
        }
        Ok(true)
    }

    fn memories(&self) -> usize {
        MAX_MEMORIES as usize
    }

    fn tables(&self) -> usize {
        MAX_TABLES as usize
    }

    fn instances(&self) -> usize {
        self.max_instances
    }
}
