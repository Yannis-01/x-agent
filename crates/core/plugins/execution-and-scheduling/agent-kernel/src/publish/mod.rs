//! 生产 EventSink（SSE 投影）与发布协调（PR-5）。
//!
//! 语义正本：contract_freeze.md 3.6–3.9（公开投影／publish_key／检查点／缺口）、
//! conformance_and_operations.md AK-AC-13/14、ports.md 4.7。EventSink 是内核内部
//! cordis／SSE／audit 适配接缝，不是第五必需宿主端口。
//!
//! 三类 ID 分离：源 `fact_id`＋`commit_seq`（恢复／因果）、`publish_key`＋
//! `payload_digest`（journal 窗口去重）、`journal_identity`／`journal_fact_id`／
//! `cursor`（journal 保存后分配）。只有取得 journal 保存回执才算 Published。

mod bus;
mod checkpoint;
mod coordinator;
mod projector;
mod sink;

use std::sync::Arc;

use agent_event_journal::EventJournal;
use agent_runtime_contracts::agent_kernel::EventSink;
use core_contracts::sse_event::{EventAppendInput, EventAppendReceipt};

pub use bus::JournalPublicationBus;
pub use checkpoint::{
    GapResetRecorded, PublishCheckpoint, PublishState, PublishStateStore, SqlitePublishStateStore,
    SuppressedEvidence,
};
pub(crate) use coordinator::durable_event;
pub use coordinator::{PublishCoordinator, PublishOutcome, TurnPublicationView};
pub use projector::{
    FactProjector, PROJECTION_VERSION, PUBLIC_EVENT_DOMAIN, ProjectionOutcome,
    kind_default_suppress, transcript_message_id,
};
pub use sink::SseEventSink;

/// 发布失败分类：保留 journal 级语义，供缺口登记区分超窗／同键异文。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationFailure {
    /// 同 publish_key 异 payload_digest。
    Conflict,
    /// 超出去重窗口。
    WindowExpired,
    /// 非法发布或目录未登记。
    Invalid,
    /// journal／总线不可用或队列满。
    Unavailable,
    /// 所属总线代次已退役。
    Retired,
}

/// 生产 EventSink 的发布接缝：接现有 SseEventBusService 的 journal 与发布键去重。
///
/// 宿主适配（bootstrap events）以 SseEventBusService 实现本接缝，使目录校验、
/// 窗口去重与在线广播沿用同一条公开路径；内核测试以独立 EventJournal 实现。
pub trait PublicationBus: Send + Sync {
    /// 发布所用的 journal（身份与 cursor 来源）。
    fn journal(&self) -> Arc<EventJournal>;
    /// Live-only text. A transport without live consumers drops it.
    fn preview(&self, _event: core_contracts::sse_event::PublicEventEnvelope) {}
    /// 以 publish_key＋payload_digest 在窗口内幂等发布，取得保存回执。
    fn publish(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, PublicationFailure>;
}

/// `agent_kernel.event_sink.v1` Service 槽：持有对象安全的 EventSink 实现。
///
/// 契约仓尚未冻结 EventSink 的 Service 包装，按 SSOT 最小摩擦先在适配侧登记；
/// 待契约仓补充后迁移（见 PR-5 报告待裁决项）。
pub struct AgentKernelEventSinkService {
    /// 对象安全的内部 EventSink 实现。
    pub api: Box<dyn EventSink>,
}

impl cordis_plugin_sdk::Service for AgentKernelEventSinkService {
    const NAME: &'static str = "agent_kernel.event_sink.v1";
}
