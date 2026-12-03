//! 会话与 Turn 协调器的 Cordis 服务入口。

mod recovery;
use crate::v1::application::AppState;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, MutexGuard, TryLockError},
};

use crate::v1::application::{AppError, SessionCoordinator, TurnSnapshot};
pub use agent_runtime_contracts::services::{AppAccessError, AppService};
use agent_runtime_contracts::services::{
    AppGuard, ApplicationBackend, ApplicationSource, ApplicationState, SessionAccess, SessionView,
};
use core_contracts::{CreateSession, SessionId, SubmitTurn, TurnId, TurnMachine, TurnState};
struct ManagedApplication {
    state: Arc<Mutex<AppState>>,
    cancellation: GenerationCancellation,
}
impl ApplicationBackend for ManagedApplication {
    fn source_id(&self) -> Option<agent_runtime_contracts::services::AppSourceId> {
        self.state.source_id()
    }
    fn is_active(&self) -> bool {
        !self.cancellation.is_cancelled()
    }
    fn lock(&self) -> Result<AppGuard<'_>, AppAccessError> {
        self.check_active()?;
        let guard = self.state.lock().map_err(|_| AppAccessError::Poisoned)?;
        self.check_active()?;
        Ok(guard_state(guard))
    }
    fn try_lock(&self) -> Result<AppGuard<'_>, AppAccessError> {
        self.check_active()?;
        let guard = self.state.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => AppAccessError::Busy,
            TryLockError::Poisoned(_) => AppAccessError::Poisoned,
        })?;
        self.check_active()?;
        Ok(guard_state(guard))
    }
}
impl ManagedApplication {
    fn check_active(&self) -> Result<(), AppAccessError> {
        self.is_active()
            .then_some(())
            .ok_or(AppAccessError::Unavailable)
    }
}
pub fn guard_state(guard: MutexGuard<'_, AppState>) -> AppGuard<'_> {
    AppGuard::new(ManagedGuard(guard))
}
struct ManagedGuard<'a>(MutexGuard<'a, AppState>);
impl SessionAccess for SessionCoordinator {
    fn active_turn(&self) -> Option<&TurnMachine> {
        self.active_turn()
    }
    fn queued_len(&self) -> usize {
        self.queued_len()
    }
    fn turn(&self, id: &TurnId) -> Option<TurnSnapshot> {
        self.turn(id)
    }
}
impl ApplicationState for ManagedGuard<'_> {
    fn queue_limit(&self) -> usize {
        self.0.queue_limit()
    }
    fn create_session(&mut self, session_id: SessionId) -> bool {
        self.0.create_session(session_id)
    }
    fn create_session_request(
        &mut self,
        session: SessionId,
        input: CreateSession,
    ) -> Result<(), AppError> {
        self.0.create_session_request(session, input)
    }
    fn submit_turn(&mut self, input: SubmitTurn) -> Result<TurnId, AppError> {
        self.0.submit_turn(input)
    }
    fn submit_turn_with(
        &mut self,
        input: SubmitTurn,
        persist: agent_runtime_contracts::services::SubmitPersistence<'_>,
    ) -> Result<TurnId, AppError> {
        self.0.submit_turn_with(input, persist)
    }
    fn submit_turn_planned_with(
        &mut self,
        input: SubmitTurn,
        persist: agent_runtime_contracts::services::AdmissionPersistence<'_>,
    ) -> Result<TurnSnapshot, AppError> {
        self.0.submit_turn_planned_with(input, persist)
    }
    fn session(&self, id: &SessionId) -> Option<SessionView<'_>> {
        self.0.session(id).map(|session| SessionView {
            session_id: session.session_id.clone(),
            backend: session,
        })
    }
    fn session_count(&self) -> usize {
        self.0.session_count()
    }
    fn forget_deleted_session(&mut self, session_id: &SessionId) {
        self.0.forget_deleted_session(session_id)
    }
    fn active_turns(&self) -> Vec<TurnSnapshot> {
        self.0.active_turns()
    }
    fn restore_session(&mut self, session_id: SessionId) {
        self.0.restore_session(session_id)
    }
    fn restore_turn(
        &mut self,
        session_id: SessionId,
        turn_id: TurnId,
        state: TurnState,
        state_version: i64,
    ) -> Result<(), AppError> {
        self.0
            .restore_turn(session_id, turn_id, state, state_version)
    }
    fn turn(&self, turn_id: &TurnId) -> Option<TurnSnapshot> {
        self.0.turn(turn_id)
    }
    fn finish_turn_with(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: agent_runtime_contracts::services::TransitionPersistence<'_>,
    ) -> Result<TurnSnapshot, AppError> {
        self.0.finish_turn_with(turn_id, expected_version, persist)
    }
    fn transition_turn_with(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        next: TurnState,
        persist: agent_runtime_contracts::services::TransitionPersistence<'_>,
    ) -> Result<TurnSnapshot, AppError> {
        self.0
            .transition_turn_with(turn_id, expected_version, next, persist)
    }
    fn cancel_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError> {
        self.0.cancel_turn(turn_id, expected_version)
    }
    fn cancel_turn_with(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: agent_runtime_contracts::services::TransitionPersistence<'_>,
    ) -> Result<TurnSnapshot, AppError> {
        self.0.cancel_turn_with(turn_id, expected_version, persist)
    }
    fn resume_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError> {
        self.0.resume_turn(turn_id, expected_version)
    }
    fn resume_turn_with(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: agent_runtime_contracts::services::ResumePersistence<'_>,
    ) -> Result<TurnSnapshot, AppError> {
        self.0.resume_turn_with(turn_id, expected_version, persist)
    }
}
#[derive(Default)]
pub struct AppPlugin;

impl AppPlugin {
    pub const fn new() -> Self {
        Self
    }
}

impl Plugin for AppPlugin {
    type Config = Arc<Mutex<AppState>>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        AppService::NAME
    }

    fn prepare(&self, state: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(state)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        state: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(
            agent_runtime_contracts::services::AppRecoveryService::new(
                recovery::ManagedApplicationRecovery {
                    state: state.clone(),
                    generation: ctx.cancellation(),
                },
            ),
        ))?;
        ctx.provide(Arc::new(AppService::new(ManagedApplication {
            state: Arc::clone(state),
            cancellation: ctx.cancellation(),
        })))?;
        Ok(())
    }
}
