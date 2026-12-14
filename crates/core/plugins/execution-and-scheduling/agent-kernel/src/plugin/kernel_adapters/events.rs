//! Product public-event projection after execution facts have committed.
use crate::publish::{FactProjector, PUBLIC_EVENT_DOMAIN, ProjectionOutcome};
use agent_core_spec::agent_kernel as spec;
use agent_runtime_contracts::agent_kernel::EventSink;
use futures_util::future::BoxFuture;
use std::sync::Arc;

pub(crate) struct FactEvents(Arc<dyn EventSink>);
impl FactEvents {
    pub(crate) fn new(events: Arc<dyn EventSink>) -> Self {
        Self(events)
    }
}

impl spec::EventSink for FactEvents {
    fn durable<'a>(
        &'a self,
        fact: spec::FactEnvelope,
    ) -> BoxFuture<'a, Result<(), spec::KernelError>> {
        Box::pin(async move {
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
            self.0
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
        self.0.ephemeral(delta)
    }
    fn audit_before_send<'a>(
        &'a self,
        record: spec::RequestAuditRecord,
    ) -> BoxFuture<'a, Result<spec::ObservationAccepted, spec::KernelError>> {
        self.0.audit_before_send(record)
    }
}
