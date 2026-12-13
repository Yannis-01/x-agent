//! 沙箱开关关闭时，所有命令都不进沙箱。
use super::super::rule::{AdmissionInput, AdmissionRule, AdmissionVerdict, HostReason};

/// 沙箱被关闭时不进沙箱。
pub struct Disabled;

impl AdmissionRule for Disabled {
    fn evaluate(&self, input: &AdmissionInput<'_>) -> Option<AdmissionVerdict> {
        (!input.settings.enabled).then(|| AdmissionVerdict::Host(HostReason::Disabled))
    }
}