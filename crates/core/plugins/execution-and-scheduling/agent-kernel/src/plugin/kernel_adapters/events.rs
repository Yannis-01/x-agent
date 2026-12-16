//! Product public-event projection after execution facts have committed.
use crate::publish::{FactProjector, PUBLIC_EVENT_DOMAIN, ProjectionOutcome};
use agent_core_spec::agent_kernel as spec;
use agent_runtime_contracts::agent_kernel::EventSink;
use futures_util::future::BoxFuture;
use std::sync::Arc;

/// Host projection that confirms committed facts before their public notification.
pub trait CommittedFactProjection: Send + Sync + 'static {
    /// Confirm facts through this sequence using the durable source record.
    fn before_publish<'a>(
        &'a self,
        turn_id: &'a agent_core_spec::TurnId,
        seq: spec::CommitSeq,
    ) -> BoxFuture<'a, Result<(), spec::KernelError>>;

    /// Resume incomplete host projection work for the lifetime of this generation.
    fn recover(self: Arc<Self>) -> BoxFuture<'static, ()>;
}

pub(crate) struct FactEvents {
    events: Arc<dyn EventSink>,
    projection: Option<Arc<dyn CommittedFactProjection>>,
}
impl FactEvents {
    pub(crate) fn new(
        events: Arc<dyn EventSink>,
        projection: Option<Arc<dyn CommittedFactProjection>>,
    ) -> Self {
        Self { events, projection }
    }
}

impl spec::EventSink for FactEvents {
    fn durable<'a>(
        &'a self,
        fact: spec::FactEnvelope,
    ) -> BoxFuture<'a, Result<(), spec::KernelError>> {
        Box::pin(async move {
            if let Some(projection) = &self.projection {
                projection
                    .before_publish(&fact.turn_id, fact.commit_seq)
                    .await?;
            }
            let ProjectionOutcome::Publish(projection) = FactProjector::new().project(&fact)?
            else {
                return Ok(());
            };
            let payload = *projection;
            let payload_digest = crate::digest::domain_digest(
                PUBLIC_EVENT_DOMAIN,
                payload.schema_version,
                &serde_json::to_value(&payload).map_err(|_| {
                    spec::KernelError::new(
                        spec::KernelErrorCode::InvalidInput,
                        "projection encoding failed",
                    )
                })?,
            )?;
            self.events
                .publish_durable(spec::DurableEvent {
                    fact_id: fact.fact_id.clone(),
                    publish_key: format!("agent_kernel:{}:{}", fact.turn_id, fact.fact_id),
                    commit_seq: fact.commit_seq,
                    run_id: fact.run_id,
                    turn_id: fact.turn_id,
                    schema_version: 1,
                    payload,
                    payload_digest,
                })
                .await?;
            Ok(())
        })
    }
    fn ephemeral<'a>(
        &'a self,
        delta: spec::EphemeralDelta,
    ) -> BoxFuture<'a, Result<(), spec::KernelError>> {
        self.events.ephemeral(delta)
    }
    fn audit_before_send<'a>(
        &'a self,
        record: spec::RequestAuditRecord,
    ) -> BoxFuture<'a, Result<spec::ObservationAccepted, spec::KernelError>> {
        self.events.audit_before_send(record)
    }
}
