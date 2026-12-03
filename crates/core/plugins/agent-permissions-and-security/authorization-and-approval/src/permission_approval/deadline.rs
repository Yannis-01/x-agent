//! Deadline and retention predicates use monotonic business time.
use permission_approval_contracts::permission_approval::*;

/// Pure expiry predicates consumed by the atomic store.
pub struct DeadlineProcessor;
impl DeadlineProcessor {
    /// Deadline equality belongs to the expired side.
    pub fn request_due(record: &AskRecord, now: u64) -> bool {
        record.view.state == AskState::Pending && now >= record.deadline_mono
    }
    /// A queued effect can expire without starting; running work must actually end.
    pub fn effect_due(record: &AskRecord, claimed: bool, now: u64) -> bool {
        record.view.effect_state == AlwaysEffectState::Pending
            && !claimed
            && record
                .effect_deadline_mono
                .is_some_and(|deadline| now >= deadline)
    }
}
