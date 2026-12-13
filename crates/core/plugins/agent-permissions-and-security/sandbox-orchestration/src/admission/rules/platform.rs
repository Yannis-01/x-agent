//! 只支持 Linux 和 Windows。
use super::super::rule::{AdmissionInput, AdmissionRule, AdmissionVerdict};

/// 当前平台不受支持时，本机没有沙箱可用。
pub struct Platform;

impl AdmissionRule for Platform {
    fn evaluate(&self, input: &AdmissionInput<'_>) -> Option<AdmissionVerdict> {
        (!input.platform_supported).then_some(AdmissionVerdict::Unavailable)
    }
}

impl Platform {
    /// 沙箱只支持 Linux 和 Windows。
    pub fn current_supported() -> bool {
        cfg!(any(target_os = "linux", windows))
    }
}