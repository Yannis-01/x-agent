//! 内核内部 EventSink 的内存参考实现（测试与演示用）。
//!
//! EventSink 是内核到公开事件／瞬态预览／请求审计的内部接缝，不是第五必需
//! 宿主端口。本实现把三类记录保存在内存日志中；`publish_durable` 的成功回执
//! 模拟一次真实 journal 保存确认（分配 journal 标识与 cursor），失败路径由
//! 调用方登记 PublicationGap，不回滚源事实。

use std::sync::Mutex;

use agent_runtime_contracts::agent_kernel::{
    DurableEvent, EphemeralDelta, EventPublishReceipt, EventSink, ObservationAccepted,
    RequestAuditRecord,
};
use core_contracts::agent_kernel::{KernelError, KernelErrorCode, PublicationGap};
use futures_util::future::BoxFuture;

/// 内存事件日志：durable／ephemeral／audit 三本账分离。
#[derive(Default)]
pub struct EventLog {
    /// 已确认保存的持久事件。
    pub durable: Vec<DurableEvent>,
    /// 在线瞬态增量（不占持久游标）。
    pub ephemeral: Vec<EphemeralDelta>,
    /// before_send 请求审计记录。
    pub audit: Vec<RequestAuditRecord>,
    /// 发布缺口诊断（不是公开业务事实）。
    pub gaps: Vec<PublicationGap>,
}

/// 内存 EventSink：记录三类接缝输出，供黄金/故障测试断言。
#[derive(Default)]
pub struct MemoryEventSink {
    log: Mutex<EventLog>,
}

impl MemoryEventSink {
    /// 创建空日志_sink。
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, EventLog>, KernelError> {
        self.log
            .lock()
            .map_err(|_| KernelError::new(KernelErrorCode::Internal, "event sink lock is poisoned"))
    }

    /// 已发布持久事件的快照。
    pub fn durable(&self) -> Result<Vec<DurableEvent>, KernelError> {
        Ok(self.lock()?.durable.clone())
    }

    /// 瞬态增量快照。
    pub fn ephemeral(&self) -> Result<Vec<EphemeralDelta>, KernelError> {
        Ok(self.lock()?.ephemeral.clone())
    }

    /// 请求审计快照。
    pub fn audit(&self) -> Result<Vec<RequestAuditRecord>, KernelError> {
        Ok(self.lock()?.audit.clone())
    }

    /// 发布缺口快照。
    pub fn gaps(&self) -> Result<Vec<PublicationGap>, KernelError> {
        Ok(self.lock()?.gaps.clone())
    }

    /// 登记一个发布缺口（内部诊断，不改写源事实）。
    pub fn record_gap(&self, gap: PublicationGap) -> Result<(), KernelError> {
        self.lock()?.gaps.push(gap);
        Ok(())
    }
}

impl EventSink for MemoryEventSink {
    fn ephemeral<'a>(&'a self, delta: EphemeralDelta) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.lock()?.ephemeral.push(delta);
            Ok(())
        })
    }

    fn publish_durable<'a>(
        &'a self,
        event: DurableEvent,
    ) -> BoxFuture<'a, Result<EventPublishReceipt, KernelError>> {
        Box::pin(async move {
            let receipt = EventPublishReceipt {
                publish_key: event.publish_key.clone(),
                payload_digest: event.payload_digest.clone(),
                journal_identity: Some("memory-journal".to_string()),
                journal_fact_id: Some(format!("journal-{}", event.fact_id.as_str())),
                cursor: Some(event.commit_seq.0.to_string()),
            };
            self.lock()?.durable.push(event);
            Ok(receipt)
        })
    }

    fn audit_before_send<'a>(
        &'a self,
        record: RequestAuditRecord,
    ) -> BoxFuture<'a, Result<ObservationAccepted, KernelError>> {
        Box::pin(async move {
            let accepted = ObservationAccepted {
                model_request_id: record.model_request_id.clone(),
                attempt_id: record.attempt_id.clone(),
                request_digest: record.request_digest.clone(),
            };
            self.lock()?.audit.push(record);
            Ok(accepted)
        })
    }
}
