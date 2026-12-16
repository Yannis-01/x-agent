//! Explicit human approval deadlines independent of transport timeouts.
use core_contracts::agent_kernel::{KernelError, KernelErrorCode};

/// Required host choice for the lifetime of a human approval request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalDeadlinePolicy {
    /// Remain pending until explicitly settled or cancelled.
    UntilCancelled,
    /// Use an explicit host-selected lifetime.
    ExpiresAfter(std::time::Duration),
}

impl ApprovalDeadlinePolicy {
    /// Resolves the persisted Unix-second deadline, rejecting invalid budgets.
    pub fn expires_at(self, now: u64) -> Result<u64, KernelError> {
        match self {
            Self::UntilCancelled => Ok(i64::MAX as u64),
            Self::ExpiresAfter(duration) => {
                let seconds = duration.as_secs();
                if seconds == 0 || duration.subsec_nanos() != 0 {
                    return Err(KernelError::new(
                        KernelErrorCode::InvalidInput,
                        "approval lifetime must be a positive whole number of seconds",
                    ));
                }
                now.checked_add(seconds)
                    .filter(|deadline| *deadline < i64::MAX as u64)
                    .ok_or_else(|| {
                        KernelError::new(
                            KernelErrorCode::InvalidInput,
                            "approval lifetime exceeds the supported timestamp range",
                        )
                    })
            }
        }
    }
}
