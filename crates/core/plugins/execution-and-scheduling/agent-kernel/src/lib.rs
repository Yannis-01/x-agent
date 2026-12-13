//! AgentKernel 插件（p4：RunStore 耐久事实基础；PR-4：持久 SQLite 后端）。
//!
//! 本 crate 交付 AgentKernel 的内存参考 [RunStore](agent_runtime_contracts::agent_kernel::RunStore)
//! 实现 [`MemoryRunStore`] 与共享同一组谓词的持久实现 [`SqliteRunStore`]：
//! 以 Turn 为写域串行执行接纳、接管、事实提交、执行门与镜像事务，
//! 提供一致读屏障与有界扫描。语义正本是 `storage_and_policy.md` 第 3/5 章与
//! `commit_and_recovery.md` 第 3.2/3.4/3.7 节；DTO 与 trait 签名以契约仓
//! `core-contracts` / `agent-runtime-contracts` 的 `agent_kernel` 模块为准。
//!
//! 两个引擎的边界：
//!
//! - 内存参考在单进程内以互斥锁串行化全部写事务（比“同 Turn 串行、跨 Turn 并行”更严格），
//!   读操作在同一锁下取得一致快照；不承诺跨进程持久性。
//! - SQLite 后端每个写事务使用 BEGIN IMMEDIATE，在事务内加载 Turn 写域、复用同一组
//!   内存谓词校验、写回并提交；TurnHead 条件写与持久 fence/revision/commit_seq
//!   高水位仲裁跨进程竞争，读在单个一致快照内完成。
//! - 写事务采用“克隆写域草稿、整体校验并应用、成功后整体换入/提交”的方式保证原子性：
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
pub mod publish;
mod store;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use r#loop::{
    AgentKernel, DefaultContextAssembler, KernelHandle, KernelPorts, MemoryEventSink,
};
pub use plugin::host_context::{AgentKernelHostContextService, HostContextRegistry};
pub use plugin::{
    Activation, AgentKernelEventSinkConfig, AgentKernelEventSinkPlugin, AgentKernelPlugin,
    AgentRuntimeProviderPlugin, SqliteRunStorePlugin,
};
pub use publish::{
    AgentKernelEventSinkService, FactProjector, GapResetRecorded, JournalPublicationBus,
    PROJECTION_VERSION, PUBLIC_EVENT_DOMAIN, ProjectionOutcome, PublicationBus, PublicationFailure,
    PublishCheckpoint, PublishCoordinator, PublishOutcome, PublishState, PublishStateStore,
    SqlitePublishStateStore, SseEventSink, SuppressedEvidence, TurnPublicationView,
    kind_default_suppress,
};
pub use store::sqlite::{SharedSqliteRunStore, SqliteRunStore};
pub use store::{MemoryRunStore, SharedRunStore};
