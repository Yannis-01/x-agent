//! Wasmtime 核心模块与受限 WASI 组件宿主。
//!
//! 编译和调用是同步操作，异步宿主应在阻塞线程运行。支持标量调用及 V1 字节 ABI。
//! 插件包经管理器验证后按签名 Manifest 的预算执行。

mod bytes_v1;
pub(crate) mod clock;
mod host;
mod limits;
mod package;
pub use crate::plugin::wasm_host as plugin;
mod runtime_health;
mod wasi;
mod wasi_probe;

pub use bytes_v1::WasmBytePlugin;
pub use host::{WasmHost, WasmPlugin};
pub use limits::{HostError, ResourceKind, WasmLimits};
pub use package::VerifiedWasmPlugin;
pub use plugin::{WasiHostPlugin, WasiHostService};
pub use runtime_health::{WasiHealthError, WasiHealthSample, WasiRuntimeHealth};
pub use wasi::{VerifiedWasiComponent, WasiProfile};
pub use wasi_probe::WasiProbeExecution;
