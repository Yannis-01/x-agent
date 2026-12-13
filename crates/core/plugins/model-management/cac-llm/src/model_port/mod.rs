//! AgentKernel ModelPort 端口适配（PR-1）。
//!
//! 包装现有 LlmRuntimeApi：路由绑定、零出站准备、一次性分发、流归一化
//! 与 Provider 物理重试；最终编码字节在传输唯一发送入口经 WireSendGate
//! 同步受理 before_send。语义正本为 ports.md 4.3/5.2 与
//! adapters_and_migration.md 3.1/3.2；DTO 与 trait 签名以锁定契约
//! agent-runtime-contracts / core-contracts 的 agent_kernel 模块为准。
//!
//! 模块选择：适配与收口落在 cac-llm（模型运行时插件）——它已依赖
//! agent_kernel 契约并拥有 HTTPS 唯一发送入口 HttpTransport；
//! model-inference-support 是无插件入口的共享库，不引入 agent_kernel
//! 依赖面。Service 发布见 crate::plugin::ModelPortPlugin。

pub mod adapter;
pub mod digest;
pub mod evidence;
pub mod mapping;
pub mod wire_gate;

pub use adapter::{
    AdapterOptions, CatalogModelBinder, KernelPreparedCall, ModelPortAdapter, ModelRuntimeBinder,
};
pub use evidence::{
    BeforeSendReceipt, ExposureCategory, ExposureEvidence, ModelDispatchEvidence,
};
pub use wire_gate::{GATE_AUDIT_UNAVAILABLE, GATE_MODEL_REQUEST_CHANGED, WireSendGate};
