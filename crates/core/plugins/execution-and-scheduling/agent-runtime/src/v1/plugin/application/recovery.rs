//! 恢复批次在应用状态的同一临界区提交。
use crate::v1::application::AppState;
use agent_runtime_contracts::{application::AppError, recovery::*};
use cordis_plugin_sdk::GenerationCancellation;
use std::sync::{Arc, Mutex};

pub(super) struct ManagedApplicationRecovery {
    pub state: Arc<Mutex<AppState>>,
    pub generation: GenerationCancellation,
}
impl RecoveryApplication for ManagedApplicationRecovery {
    fn is_active(&self) -> bool {
        !self.generation.is_cancelled()
    }
    fn restore_batch(
        &self,
        plan: &RecoveryPlan,
        sessions: &[String],
    ) -> Result<usize, RecoveryError> {
        if !self.is_active() {
            return Err(RecoveryError::Application(AppError::InvalidRequest));
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| RecoveryError::Application(AppError::InvalidRequest))?;
        if !self.is_active() {
            return Err(RecoveryError::Application(AppError::InvalidRequest));
        }
        RecoveryTarget::restore_batch(&mut *state, plan, sessions)
    }
}
