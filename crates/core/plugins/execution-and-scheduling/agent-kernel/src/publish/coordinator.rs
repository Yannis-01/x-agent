//! 发布协调器：以 RunStore.scan_publishable 有界扫描已提交源事实，按固定
//! projection_version 投影并经 EventSink 发布，维护连续前缀检查点、缺口登记与
//! reset 协调（contract_freeze.md 3.8，conformance AK-AC-13/14）。
//!
//! 扫描位置只用于本 Turn 的源事实扫描；重启可从已处理前缀重扫并依赖窗口内去重。
//! 公开前缀永不越过缺口；已处理前缀只有在缺口 reset 持久登记后才越过。

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{
    DurableEvent, EventSink, PublicFactProjection, PublishScan, RunStore,
};
use core_contracts::TurnId;
use core_contracts::agent_kernel::{
    ApprovalResolution, CommitSeq, DurableFact, FactEnvelope, KernelError, KernelErrorCode,
    PublicationGap, RunTerminal, ToolOutcome,
};

use super::checkpoint::{PublishState, PublishStateStore, gap_reason, now_timestamp};
use super::projector::{FactProjector, PUBLIC_EVENT_DOMAIN, ProjectionOutcome};
use crate::digest;

/// 一次发布扫描的结果。
#[derive(Clone, Debug)]
pub struct PublishOutcome {
    /// 扫描结束（或停在缺口）时的持久发布状态。
    pub state: PublishState,
    /// 若停在永久缺口，缺口的 commit_seq。
    pub stopped_at_gap: Option<u64>,
}

/// 从持久事实重建的 Turn 公开视图（不依赖任何瞬态增量）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnPublicationView {
    /// 写域 Turn。
    pub turn_id: TurnId,
    /// 唯一终态（若有）。
    pub terminal: Option<RunTerminal>,
    /// 已答复审批及其稳定原因类别。
    pub resolved_approvals: Vec<(String, String)>,
    /// 工具结果及其稳定状态类别。
    pub tool_outcomes: Vec<(String, String)>,
    /// 已包含的最高源 commit_seq。
    pub source_commit_seq: u64,
}

/// 发布协调器：RunStore 扫描＋白名单投影＋EventSink 发布＋检查点持久化。
pub struct PublishCoordinator {
    store: Arc<dyn RunStore>,
    sink: Arc<dyn EventSink>,
    state: Arc<dyn PublishStateStore>,
    projector: Arc<FactProjector>,
    page_limit: u32,
}

impl PublishCoordinator {
    /// 以必需接缝构造协调器；页大小有界。
    pub fn new(
        store: Arc<dyn RunStore>,
        sink: Arc<dyn EventSink>,
        state: Arc<dyn PublishStateStore>,
        projector: Arc<FactProjector>,
        page_limit: u32,
    ) -> Self {
        Self {
            store,
            sink,
            state,
            projector,
            page_limit: page_limit.max(1),
        }
    }

    /// 读取一个 Turn 的持久发布状态。
    pub fn checkpoint(&self, turn_id: &TurnId) -> Result<PublishState, KernelError> {
        self.state.load(turn_id)
    }

    /// 扫描并发布一个 Turn 的已提交源事实，直到扫尽或停在永久缺口。
    pub async fn publish_turn(&self, turn_id: &TurnId) -> Result<PublishOutcome, KernelError> {
        let mut state = self.state.load(turn_id)?;
        loop {
            let batch = self
                .store
                .scan_publishable(PublishScan {
                    turn_id: turn_id.clone(),
                    after: Some(CommitSeq(state.checkpoint.processed_prefix)),
                    limit: self.page_limit,
                })
                .await?;
            if batch.facts.is_empty() {
                break;
            }
            for envelope in &batch.facts {
                let seq = envelope.commit_seq.0;
                match self
                    .projector
                    .project_stored(envelope, self.store.as_ref())
                    .await?
                {
                    ProjectionOutcome::Suppress => {
                        state.record_suppressed(envelope.fact_id.clone(), seq);
                        self.state.save(&state)?;
                    }
                    ProjectionOutcome::Publish(projections) => {
                        let mut published = false;
                        for projection in projections {
                            let event = durable_event(envelope, projection)?;
                            match self.sink.publish_durable(event.clone()).await {
                                Ok(receipt) => published |= receipt.journal_fact_id.is_some(),
                                Err(error) => {
                                    state.register_gap(PublicationGap {
                                        publish_key: event.publish_key,
                                        source_fact_id: event.fact_id,
                                        turn_id: event.turn_id,
                                        commit_seq: event.commit_seq,
                                        payload_digest: event.payload_digest,
                                        reason: gap_reason(error.code),
                                        detected_at: now_timestamp(),
                                    });
                                    self.state.save(&state)?;
                                    return Ok(PublishOutcome {
                                        state,
                                        stopped_at_gap: Some(seq),
                                    });
                                }
                            }
                        }
                        if published {
                            state.advance_processed(seq);
                        } else {
                            state.record_suppressed(envelope.fact_id.clone(), seq);
                        }
                        self.state.save(&state)?;
                    }
                }
            }
            if batch.next.is_none() {
                break;
            }
        }
        Ok(PublishOutcome {
            state,
            stopped_at_gap: None,
        })
    }

    /// 登记缺口 reset：缺口与受影响视图基线持久化后，已处理前缀才可越过缺口。
    pub fn record_reset(
        &self,
        turn_id: &TurnId,
        publish_key: &str,
    ) -> Result<PublishState, KernelError> {
        let mut state = self.state.load(turn_id)?;
        state.record_reset(publish_key)?;
        self.state.save(&state)?;
        Ok(state)
    }

    /// 丢弃全部瞬态增量后，仅从持久源事实重建 Turn 公开视图（AK-AC-14）。
    /// 只读查询，不调用 resume，也不回放旧预览。
    pub async fn rebuild_view(&self, turn_id: &TurnId) -> Result<TurnPublicationView, KernelError> {
        let mut view = TurnPublicationView {
            turn_id: turn_id.clone(),
            terminal: None,
            resolved_approvals: Vec::new(),
            tool_outcomes: Vec::new(),
            source_commit_seq: 0,
        };
        let mut after = None;
        loop {
            let batch = self
                .store
                .scan_publishable(PublishScan {
                    turn_id: turn_id.clone(),
                    after,
                    limit: self.page_limit,
                })
                .await?;
            for envelope in &batch.facts {
                view.source_commit_seq = envelope.commit_seq.0;
                match &envelope.fact {
                    DurableFact::RunTerminal { terminal } => view.terminal = Some(*terminal),
                    DurableFact::ApprovalResolved {
                        approval_id,
                        resolution,
                    } => {
                        let reply = match resolution {
                            ApprovalResolution::Approved(_) => "once",
                            ApprovalResolution::Denied | ApprovalResolution::Cancelled => "reject",
                            ApprovalResolution::Expired => "timeout",
                            _ => "internal",
                        };
                        view.resolved_approvals
                            .push((approval_id.as_str().to_string(), reply.to_string()));
                    }
                    DurableFact::ToolOutcomeCommitted {
                        call_id, outcome, ..
                    } => {
                        let state = match outcome {
                            ToolOutcome::Succeeded(_) => "completed",
                            ToolOutcome::Failed(_)
                            | ToolOutcome::Denied(_)
                            | ToolOutcome::Cancelled(_) => "error",
                            ToolOutcome::OutcomeUnknown(_) => "unknown",
                        };
                        view.tool_outcomes
                            .push((call_id.as_str().to_string(), state.to_string()));
                    }
                    _ => {}
                }
            }
            match batch.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        Ok(view)
    }
}

/// 由源事实信封与公开投影构造确定性 DurableEvent。
pub(crate) fn durable_event(
    envelope: &FactEnvelope,
    projection: PublicFactProjection,
) -> Result<DurableEvent, KernelError> {
    let value = serde_json::to_value(&projection).map_err(|_| {
        KernelError::new(
            KernelErrorCode::Internal,
            "public projection serialization failed",
        )
    })?;
    let payload_digest =
        digest::domain_digest(PUBLIC_EVENT_DOMAIN, projection.schema_version, &value)?;
    let mut publish_key = format!("agent_kernel:{}:{}", envelope.turn_id, envelope.fact_id);
    if projection.event_type == "message.updated" {
        publish_key.push_str(":assistant-message");
    } else if projection.event_type == "session.error" {
        publish_key.push_str(":error");
    } else if projection
        .wire_payload
        .pointer("/part/type")
        .and_then(|v| v.as_str())
        == Some("tool")
    {
        publish_key.push_str(":tool:");
        publish_key.push_str(&projection.object_key);
    }
    Ok(DurableEvent {
        fact_id: envelope.fact_id.clone(),
        publish_key,
        commit_seq: envelope.commit_seq,
        run_id: envelope.run_id.clone(),
        turn_id: envelope.turn_id.clone(),
        schema_version: 1,
        payload: projection,
        payload_digest,
    })
}
