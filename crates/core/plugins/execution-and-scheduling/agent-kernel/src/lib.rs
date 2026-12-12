//! AgentKernel 插件（p4：RunStore 耐久事实基础）。
//!
//! 本 crate 当前交付 AgentKernel 的内存参考 [RunStore](agent_runtime_contracts::agent_kernel::RunStore)
//! 实现 [`MemoryRunStore`]：以 Turn 为写域串行执行接纳、接管、事实提交、执行门与镜像事务，
//! 提供一致读屏障与有界扫描。语义正本是 `storage_and_policy.md` 第 3/5 章与
//! `commit_and_recovery.md` 第 3.2/3.4/3.7 节；DTO 与 trait 签名以契约仓
//! `core-contracts` / `agent-runtime-contracts` 的 `agent_kernel` 模块为准。
//!
//! 内存参考实现的边界：
//!
//! - 单进程内以互斥锁串行化全部写事务（比“同 Turn 串行、跨 Turn 并行”更严格），
//!   读操作在同一锁下取得一致快照；不承诺跨进程持久性。
//! - 写事务采用“克隆写域草稿、整体校验并应用、成功后整体换入”的方式保证原子性：
//!   任何一步失败都不留下半批事实、回执或投影。
//! - 摘要采用 RFC 8785 风格规范化 JSON＋SHA-256（见 [`digest`] 模块的域约定），
//!   域字符串待契约冻结后对齐。
//!
//! Cordis 适配入口 [`plugin`] 在本代次发布 `agent_kernel.run_store.v1` 服务；
//! 逻辑插件身份见 [`DESCRIPTOR`]。LoopDriver／RecoveryCoordinator 等内核组件留待 p5。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod descriptor;
pub mod digest;
pub mod r#loop;
pub mod plugin;
mod store;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use r#loop::{AgentKernel, DefaultContextAssembler, KernelHandle, KernelPorts, MemoryEventSink};
pub use plugin::{Activation, AgentKernelPlugin};
pub use store::{MemoryRunStore, SharedRunStore};
