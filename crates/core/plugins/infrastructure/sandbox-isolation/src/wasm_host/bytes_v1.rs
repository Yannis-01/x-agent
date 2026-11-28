//! Core Wasm V1 字节 ABI。输入输出在宿主和来宾的内存边界上复制。

use crate::wasm_host::{HostError, ResourceKind, WasmHost, WasmPlugin, host::invocation_error};
use wasmtime::{ExternType, Module, ValType};

const MEMORY: &str = "memory";
const ALLOCATE: &str = "codeagent-alloc-v1";
const INVOKE: &str = "codeagent-invoke-v1";
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// 已验证 V1 字节 ABI 的纯计算插件。
pub struct WasmBytePlugin(pub(super) WasmPlugin);

impl WasmHost {
    /// V1 ABI 导出 memory32、`alloc(size) → pointer` 及
    /// `invoke(pointer, size) → (pointer, size)`，所有参数和结果为 Wasm i32。
    /// 指针和大小按无符号解释，来宾为输入保留可写区域。
    /// 此入口处理已由调用方信任的字节。外部插件包使用 `load_verified_package`。
    pub fn load_bytes_v1(&self, bytes: &[u8]) -> Result<WasmBytePlugin, HostError> {
        let plugin = self.load(bytes)?;
        if !matches!(
            plugin.module.get_export(MEMORY),
            Some(ExternType::Memory(memory)) if !memory.is_64() && !memory.is_shared()
        ) {
            return Err(HostError::ExportMismatch(
                "expected private memory32 export named memory".into(),
            ));
        }
        check_signature(&plugin.module, ALLOCATE, 1)?;
        check_signature(&plugin.module, INVOKE, 2)?;
        Ok(WasmBytePlugin(plugin))
    }
}

impl WasmBytePlugin {
    /// 单向载荷最多 1 MiB，每次调用在独立 Store 中完成，结束时释放来宾内存。
    pub fn invoke(&self, input: &[u8]) -> Result<Vec<u8>, HostError> {
        if input.len() > MAX_MESSAGE_BYTES {
            return Err(HostError::ResourceExhausted(ResourceKind::MessageBytes));
        }
        self.0.with_instance(|store, instance| {
            let memory = instance.get_memory(&mut *store, MEMORY).ok_or_else(|| {
                HostError::ExportMismatch("missing validated memory export".into())
            })?;
            let allocate = instance
                .get_typed_func::<u32, u32>(&mut *store, ALLOCATE)
                .map_err(|error| HostError::ExportMismatch(error.to_string()))?;
            let invoke = instance
                .get_typed_func::<(u32, u32), (u32, u32)>(&mut *store, INVOKE)
                .map_err(|error| HostError::ExportMismatch(error.to_string()))?;
            let size = input.len() as u32;
            let pointer = allocate
                .call(&mut *store, size)
                .map_err(|error| invocation_error(error, store.data()))?;
            memory
                .write(&mut *store, pointer as usize, input)
                .map_err(|_| HostError::InvalidGuestMemory)?;

            let (pointer, size) = invoke
                .call(&mut *store, (pointer, size))
                .map_err(|error| invocation_error(error, store.data()))?;
            let size = size as usize;
            if size > MAX_MESSAGE_BYTES {
                return Err(HostError::ResourceExhausted(ResourceKind::MessageBytes));
            }
            // 在复制前校验来宾给出的整个范围，含零长度及整数溢出。
            let start = pointer as usize;
            let end = start
                .checked_add(size)
                .ok_or(HostError::InvalidGuestMemory)?;
            let output = memory
                .data(&*store)
                .get(start..end)
                .ok_or(HostError::InvalidGuestMemory)?;
            Ok(output.to_vec())
        })
    }
}

fn check_signature(module: &Module, name: &str, arity: usize) -> Result<(), HostError> {
    if let Some(ExternType::Func(signature)) = module.get_export(name)
        && all_i32(signature.params(), arity)
        && all_i32(signature.results(), arity)
    {
        return Ok(());
    }
    Err(HostError::ExportMismatch(format!(
        "expected {name} with {arity} i32 parameters and {arity} i32 results"
    )))
}

fn all_i32(mut types: impl ExactSizeIterator<Item = ValType>, arity: usize) -> bool {
    types.len() == arity && types.all(|ty| matches!(ty, ValType::I32))
}
