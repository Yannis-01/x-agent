//! 应用协调端口。锁、队列、幂等缓存与提交算法由应用插件持有。
use agent_contracts::application::{AppError, TurnSnapshot, TurnTransition};
use agent_contracts::{CreateSession, SessionId, SubmitTurn, TurnId, TurnMachine, TurnState};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct AppSourceId(Arc<()>);
impl AppSourceId {
    pub fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
pub trait ApplicationSource {
    fn source_id(&self) -> Option<AppSourceId>;
}
impl<T: ApplicationSource> ApplicationSource for Arc<Mutex<T>> {
    fn source_id(&self) -> Option<AppSourceId> {
        self.lock().ok()?.source_id()
    }
}
pub trait SessionAccess {
    fn active_turn(&self) -> Option<&TurnMachine>;
    fn queued_len(&self) -> usize;
    fn turn(&self, id: &TurnId) -> Option<TurnSnapshot>;
}
pub struct SessionView<'a> {
    pub session_id: SessionId,
    pub backend: &'a dyn SessionAccess,
}
impl<'a> SessionView<'a> {
    pub fn active_turn(&self) -> Option<&'a TurnMachine> {
        self.backend.active_turn()
    }
    pub fn queued_len(&self) -> usize {
        self.backend.queued_len()
    }
    pub fn turn(&self, id: &TurnId) -> Option<TurnSnapshot> {
        self.backend.turn(id)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppAccessError {
    Unavailable,
    Busy,
    Poisoned,
}
pub trait ApplicationBackend: Send + Sync + 'static {
    fn source_id(&self) -> Option<AppSourceId>;
    fn is_active(&self) -> bool;
    fn lock(&self) -> Result<AppGuard<'_>, AppAccessError>;
    fn try_lock(&self) -> Result<AppGuard<'_>, AppAccessError>;
}
pub struct AppService(Arc<dyn ApplicationBackend>);
impl AppService {
    pub fn new(backend: impl ApplicationBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
    pub fn owns_state(&self, source: &impl ApplicationSource) -> bool {
        self.0
            .source_id()
            .zip(source.source_id())
            .is_some_and(|(a, b)| a.same_source(&b))
    }
    pub fn lock(&self) -> Result<AppGuard<'_>, AppAccessError> {
        self.0.lock()
    }
    pub fn try_lock(&self) -> Result<AppGuard<'_>, AppAccessError> {
        self.0.try_lock()
    }
}
impl cordis_kernel::Service for AppService {
    const NAME: &'static str = "codeagent.application";
}
pub trait ApplicationState {
    fn queue_limit(&self) -> usize;
    fn create_session(&mut self, session_id: SessionId) -> bool;
    fn create_session_request(
        &mut self,
        session: SessionId,
        input: CreateSession,
    ) -> Result<(), AppError>;
    fn submit_turn(&mut self, input: SubmitTurn) -> Result<TurnId, AppError>;
    fn submit_turn_with(
        &mut self,
        input: SubmitTurn,
        persist: &mut dyn FnMut(&TurnId, &SubmitTurn) -> Result<(), AppError>,
    ) -> Result<TurnId, AppError>;
    fn submit_turn_planned_with(
        &mut self,
        input: SubmitTurn,
        persist: &mut AdmissionPersistence<'_>,
    ) -> Result<TurnSnapshot, AppError>;
    fn session(&self, id: &SessionId) -> Option<SessionView<'_>>;
    fn session_count(&self) -> usize;
    fn forget_deleted_session(&mut self, session_id: &SessionId);
    fn active_turns(&self) -> Vec<TurnSnapshot>;
    fn restore_session(&mut self, session_id: SessionId);
    fn restore_turn(
        &mut self,
        session_id: SessionId,
        turn_id: TurnId,
        state: TurnState,
        state_version: i64,
    ) -> Result<(), AppError>;
    fn turn(&self, turn_id: &TurnId) -> Option<TurnSnapshot>;
    fn finish_turn_with(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: &mut TransitionPersistence<'_>,
    ) -> Result<TurnSnapshot, AppError>;
    fn transition_turn_with(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        next: TurnState,
        persist: &mut TransitionPersistence<'_>,
    ) -> Result<TurnSnapshot, AppError>;
    fn cancel_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError>;
    fn cancel_turn_with(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: &mut TransitionPersistence<'_>,
    ) -> Result<TurnSnapshot, AppError>;
    fn resume_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError>;
    fn resume_turn_with(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: &mut dyn FnMut(&TurnTransition) -> Result<(), AppError>,
    ) -> Result<TurnSnapshot, AppError>;
}
pub struct AppGuard<'a>(Box<dyn ApplicationState + 'a>);
impl<'a> AppGuard<'a> {
    pub fn new(backend: impl ApplicationState + 'a) -> Self {
        Self(Box::new(backend))
    }
    pub fn queue_limit(&self) -> usize {
        self.0.queue_limit()
    }
    pub fn create_session(&mut self, session_id: SessionId) -> bool {
        self.0.create_session(session_id)
    }
    pub fn create_session_request(
        &mut self,
        session: SessionId,
        input: CreateSession,
    ) -> Result<(), AppError> {
        self.0.create_session_request(session, input)
    }
    pub fn submit_turn(&mut self, input: SubmitTurn) -> Result<TurnId, AppError> {
        self.0.submit_turn(input)
    }
    pub fn submit_turn_with<E>(
        &mut self,
        input: SubmitTurn,
        persist: impl FnOnce(&TurnId, &SubmitTurn) -> Result<(), E>,
    ) -> Result<TurnId, E>
    where
        E: From<AppError>,
    {
        let mut persist = Some(persist);
        let mut original_error = None;
        let mut erased = |arg0: &TurnId, arg1: &SubmitTurn| match persist
            .take()
            .expect("persistence callback invoked once")(
            arg0, arg1
        ) {
            Ok(()) => Ok(()),
            Err(error) => {
                original_error = Some(error);
                Err(AppError::InvalidRequest)
            }
        };
        let result = self.0.submit_turn_with(input, &mut erased);
        match original_error {
            Some(error) => Err(error),
            None => result.map_err(E::from),
        }
    }
    pub fn submit_turn_planned_with<E>(
        &mut self,
        input: SubmitTurn,
        persist: impl FnOnce(&TurnSnapshot, &SubmitTurn, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        let mut persist = Some(persist);
        let mut original_error = None;
        let mut erased =
            |arg0: &TurnSnapshot, arg1: &SubmitTurn, arg2: Option<&TurnTransition>| match persist
                .take()
                .expect("persistence callback invoked once")(
                arg0, arg1, arg2,
            ) {
                Ok(()) => Ok(()),
                Err(error) => {
                    original_error = Some(error);
                    Err(AppError::InvalidRequest)
                }
            };
        let result = self.0.submit_turn_planned_with(input, &mut erased);
        match original_error {
            Some(error) => Err(error),
            None => result.map_err(E::from),
        }
    }
    pub fn session(&self, id: &SessionId) -> Option<SessionView<'_>> {
        self.0.session(id)
    }
    pub fn session_count(&self) -> usize {
        self.0.session_count()
    }
    pub fn forget_deleted_session(&mut self, session_id: &SessionId) {
        self.0.forget_deleted_session(session_id)
    }
    pub fn active_turns(&self) -> Vec<TurnSnapshot> {
        self.0.active_turns()
    }
    pub fn restore_session(&mut self, session_id: SessionId) {
        self.0.restore_session(session_id)
    }
    pub fn restore_turn(
        &mut self,
        session_id: SessionId,
        turn_id: TurnId,
        state: TurnState,
        state_version: i64,
    ) -> Result<(), AppError> {
        self.0
            .restore_turn(session_id, turn_id, state, state_version)
    }
    pub fn turn(&self, turn_id: &TurnId) -> Option<TurnSnapshot> {
        self.0.turn(turn_id)
    }
    pub fn finish_turn_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        let mut persist = Some(persist);
        let mut original_error = None;
        let mut erased = |arg0: &TurnTransition, arg1: Option<&TurnTransition>| match persist
            .take()
            .expect("persistence callback invoked once")(
            arg0, arg1
        ) {
            Ok(()) => Ok(()),
            Err(error) => {
                original_error = Some(error);
                Err(AppError::InvalidRequest)
            }
        };
        let result = self
            .0
            .finish_turn_with(turn_id, expected_version, &mut erased);
        match original_error {
            Some(error) => Err(error),
            None => result.map_err(E::from),
        }
    }
    pub fn transition_turn_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        next: TurnState,
        persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        let mut persist = Some(persist);
        let mut original_error = None;
        let mut erased = |arg0: &TurnTransition, arg1: Option<&TurnTransition>| match persist
            .take()
            .expect("persistence callback invoked once")(
            arg0, arg1
        ) {
            Ok(()) => Ok(()),
            Err(error) => {
                original_error = Some(error);
                Err(AppError::InvalidRequest)
            }
        };
        let result = self
            .0
            .transition_turn_with(turn_id, expected_version, next, &mut erased);
        match original_error {
            Some(error) => Err(error),
            None => result.map_err(E::from),
        }
    }
    pub fn cancel_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError> {
        self.0.cancel_turn(turn_id, expected_version)
    }
    pub fn cancel_turn_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        let mut persist = Some(persist);
        let mut original_error = None;
        let mut erased = |arg0: &TurnTransition, arg1: Option<&TurnTransition>| match persist
            .take()
            .expect("persistence callback invoked once")(
            arg0, arg1
        ) {
            Ok(()) => Ok(()),
            Err(error) => {
                original_error = Some(error);
                Err(AppError::InvalidRequest)
            }
        };
        let result = self
            .0
            .cancel_turn_with(turn_id, expected_version, &mut erased);
        match original_error {
            Some(error) => Err(error),
            None => result.map_err(E::from),
        }
    }
    pub fn resume_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError> {
        self.0.resume_turn(turn_id, expected_version)
    }
    pub fn resume_turn_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: impl FnOnce(&TurnTransition) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        let mut persist = Some(persist);
        let mut original_error = None;
        let mut erased = |arg0: &TurnTransition| match persist
            .take()
            .expect("persistence callback invoked once")(
            arg0
        ) {
            Ok(()) => Ok(()),
            Err(error) => {
                original_error = Some(error);
                Err(AppError::InvalidRequest)
            }
        };
        let result = self
            .0
            .resume_turn_with(turn_id, expected_version, &mut erased);
        match original_error {
            Some(error) => Err(error),
            None => result.map_err(E::from),
        }
    }
}

/// Admission persistence runs at most once in the coordinator lock; replay can skip it.
pub type AdmissionPersistence<'a> =
    dyn FnMut(&TurnSnapshot, &SubmitTurn, Option<&TurnTransition>) -> Result<(), AppError> + 'a;
/// The backend commits memory only after this persistence operation succeeds.
pub type TransitionPersistence<'a> =
    dyn FnMut(&TurnTransition, Option<&TurnTransition>) -> Result<(), AppError> + 'a;
