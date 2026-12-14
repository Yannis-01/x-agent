//! 已取消的调用不再做任何事。
use super::super::rule::{AdmissionInput, AdmissionRule, AdmissionVerdict};

/// 调用已被取消时取消。
pub struct Cancelled;

impl AdmissionRule for Cancelled {
    fn evaluate(&self, input: &AdmissionInput<'_>) -> Option<AdmissionVerdict> {
        input.cancelled.then_some(AdmissionVerdict::Cancelled)
    }
}