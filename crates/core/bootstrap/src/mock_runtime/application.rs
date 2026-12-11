//! v1 应用层（会话与 Turn 协调器）的 mock。
//!
//! 数据契约来自 `agent_runtime_contracts`；这里提供最小内存状态，让宿主的 HTTP 适配
//! 和恢复装配继续编译。持久 Turn 的受理、迁移和完成一律返回错误，不再执行。

use crate::mock_runtime::agent_loop::TurnMachine;
pub use agent_runtime_contracts::{AppError, SESSION_QUEUE_LIMIT, TurnSnapshot, TurnTransition};
use agent_runtime_contracts::{
    recovery::{RecoveryError, RecoveryPlan},
    services::AppRecoveryService,
};
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::{Budget, SessionId, SubmitTurn, TurnId, TurnState};
use std::{
    collections::HashMap,
    convert::Infallible,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex, MutexGuard, TryLockError},
};

/// 访问应用状态时的失败分类。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppAccessError {
    Unavailable,
    Busy,
    Poisoned,
}

/// 已注册的会话及其 Turn。
#[derive(Default)]
struct SessionState {
    turns: Vec<TurnMachine>,
}

/// mock 应用状态：只保存恢复出的会话和 Turn 快照。
pub struct AppState {
    sessions: HashMap<SessionId, SessionState>,
    queue_limit: usize,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            sessions: HashMap::new(),
            queue_limit: SESSION_QUEUE_LIMIT,
        }
    }
}

impl AppState {
    /// 恢复既有记录时可下调队列容量。
    pub fn with_queue_limit(queue_limit: usize) -> Result<Self, AppError> {
        if !(1..=SESSION_QUEUE_LIMIT).contains(&queue_limit) {
            return Err(AppError::InvalidRequest);
        }
        Ok(Self {
            queue_limit,
            ..Self::default()
        })
    }

    pub fn queue_limit(&self) -> usize {
        self.queue_limit
    }

    /// mock 持久 Turn 已下线：任何受理都返回不可用。
    pub fn submit_turn_planned_with<E>(
        &mut self,
        _input: SubmitTurn,
        _persist: impl FnOnce(&TurnSnapshot, &SubmitTurn, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        Err(E::from(AppError::InvalidRequest))
    }

    pub fn session(&self, id: &SessionId) -> Option<SessionView<'_>> {
        self.sessions.get(id).map(|session| SessionView {
            session_id: id.clone(),
            session,
        })
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub fn active_turns(&self) -> Vec<TurnSnapshot> {
        Vec::new()
    }

    pub fn restore_session(&mut self, session_id: SessionId) {
        self.sessions.entry(session_id).or_default();
    }

    pub fn restore_turn(
        &mut self,
        session_id: SessionId,
        turn_id: TurnId,
        state: TurnState,
        state_version: i64,
    ) -> Result<(), AppError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(AppError::UnknownSession)?;
        let mut machine = TurnMachine::new(turn_id, Budget::new(0, 0));
        machine.state = state;
        machine.state_version = state_version;
        session.turns.push(machine);
        Ok(())
    }

    pub fn turn(&self, turn_id: &TurnId) -> Option<TurnSnapshot> {
        self.sessions.iter().find_map(|(session_id, session)| {
            session
                .turns
                .iter()
                .find(|turn| &turn.turn_id == turn_id)
                .map(|turn| snapshot(session_id, turn))
        })
    }

    /// mock 持久 Turn 已下线：完成结算一律返回未知 Turn。
    pub fn finish_turn_with<E>(
        &mut self,
        _turn_id: &TurnId,
        _expected_version: i64,
        _persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        Err(E::from(AppError::UnknownTurn))
    }

    pub fn transition_turn_with<E>(
        &mut self,
        _turn_id: &TurnId,
        _expected_version: i64,
        _next: TurnState,
        _persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        Err(E::from(AppError::UnknownTurn))
    }

    pub fn cancel_turn_with<E>(
        &mut self,
        _turn_id: &TurnId,
        _expected_version: i64,
        _persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        Err(E::from(AppError::UnknownTurn))
    }

    pub fn resume_turn_with<E>(
        &mut self,
        _turn_id: &TurnId,
        _expected_version: i64,
        _persist: impl FnOnce(&TurnTransition) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        Err(E::from(AppError::UnknownTurn))
    }
}

fn snapshot(session_id: &SessionId, turn: &TurnMachine) -> TurnSnapshot {
    TurnSnapshot {
        turn_id: turn.turn_id.clone(),
        session_id: session_id.clone(),
        state: turn.state,
        state_version: turn.state_version,
    }
}

/// 单个会话的只读视图。
pub struct SessionView<'a> {
    pub session_id: SessionId,
    session: &'a SessionState,
}

impl<'a> SessionView<'a> {
    pub fn active_turn(&self) -> Option<&'a TurnMachine> {
        self.session
            .turns
            .iter()
            .find(|turn| matches!(turn.state, TurnState::Running | TurnState::Admitted))
    }

    pub fn turn(&self, id: &TurnId) -> Option<TurnSnapshot> {
        self.session
            .turns
            .iter()
            .find(|turn| &turn.turn_id == id)
            .map(|turn| snapshot(&self.session_id, turn))
    }
}

/// 应用状态读锁。
pub struct AppGuard<'a>(MutexGuard<'a, AppState>);

impl<'a> AppGuard<'a> {
    fn new(guard: MutexGuard<'a, AppState>) -> Self {
        Self(guard)
    }
}

impl Deref for AppGuard<'_> {
    type Target = AppState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for AppGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// 把互斥守卫包装为应用状态守卫。
pub fn guard_state(guard: MutexGuard<'_, AppState>) -> AppGuard<'_> {
    AppGuard::new(guard)
}

/// 发布到 Cordis 的应用服务。
pub struct AppService {
    state: Arc<Mutex<AppState>>,
    cancellation: GenerationCancellation,
}

impl Service for AppService {
    const NAME: &'static str = "codeagent.application";
}

impl AppService {
    pub fn new(state: Arc<Mutex<AppState>>, cancellation: GenerationCancellation) -> Self {
        Self {
            state,
            cancellation,
        }
    }

    /// 插件代次退役后，服务句柄不再接受任何读写。
    pub fn is_active(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    pub fn owns_state(&self, state: &Arc<Mutex<AppState>>) -> bool {
        Arc::ptr_eq(&self.state, state)
    }

    pub fn lock(&self) -> Result<AppGuard<'_>, AppAccessError> {
        self.ensure_active()?;
        self.state
            .lock()
            .map(AppGuard::new)
            .map_err(|_| AppAccessError::Poisoned)
    }

    pub fn try_lock(&self) -> Result<AppGuard<'_>, AppAccessError> {
        self.ensure_active()?;
        self.state
            .try_lock()
            .map(AppGuard::new)
            .map_err(|error| match error {
                TryLockError::WouldBlock => AppAccessError::Busy,
                TryLockError::Poisoned(_) => AppAccessError::Poisoned,
            })
    }

    fn ensure_active(&self) -> Result<(), AppAccessError> {
        self.is_active()
            .then_some(())
            .ok_or(AppAccessError::Unavailable)
    }
}

/// 恢复端口：mock 不提交任何恢复动作。
struct MockApplicationRecovery {
    cancellation: GenerationCancellation,
}

impl agent_runtime_contracts::RecoveryApplication for MockApplicationRecovery {
    fn is_active(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    fn restore_batch(
        &self,
        _plan: &RecoveryPlan,
        _sessions: &[String],
    ) -> Result<usize, RecoveryError> {
        Ok(0)
    }
}

/// 把应用状态挂载为 Cordis 服务。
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
        context: PluginRunContext,
        state: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(AppRecoveryService::new(MockApplicationRecovery {
            cancellation: context.cancellation(),
        })))?;
        context.provide(Arc::new(AppService::new(
            state.clone(),
            context.cancellation(),
        )))?;
        Ok(())
    }
}
