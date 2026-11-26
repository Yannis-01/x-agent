//! 多 Session 应用状态容器。

use crate::{AppError, SESSION_QUEUE_LIMIT, SessionCoordinator, TurnSnapshot, TurnTransition};
use agent_contracts::{CreateSession, IdempotencyKey, SessionId, SubmitTurn, TurnId, TurnState};
use std::collections::HashMap;

pub struct AppState {
    source: agent_service_contracts::AppSourceId,
    sessions: HashMap<SessionId, SessionCoordinator>,
    session_creations: HashMap<IdempotencyKey, (SessionId, CreateSession)>,
    queue_limit: usize,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            source: Default::default(),
            sessions: HashMap::new(),
            session_creations: HashMap::new(),
            queue_limit: SESSION_QUEUE_LIMIT,
        }
    }
}

impl AppState {
    /// Profile 可下调固定上限，恢复既有记录时仍保留原容量中的队列项。
    pub fn with_queue_limit(queue_limit: usize) -> Result<Self, AppError> {
        if !(1..=SESSION_QUEUE_LIMIT).contains(&queue_limit) {
            return Err(AppError::InvalidRequest);
        }
        Ok(Self {
            queue_limit,
            ..Self::default()
        })
    }

    /// 活动 Turn 和等待项共用的 Session 接纳上限。
    pub fn queue_limit(&self) -> usize {
        self.queue_limit
    }

    /// 注册 Session，标识已存在时返回 false。
    pub fn create_session(&mut self, session_id: SessionId) -> bool {
        if self.sessions.contains_key(&session_id) {
            return false;
        }
        self.sessions.insert(
            session_id.clone(),
            SessionCoordinator::with_queue_limit(session_id, self.queue_limit),
        );
        true
    }

    /// 无 SQLite 的单进程模式仍保持完整创建命令的幂等语义。
    pub fn create_session_request(
        &mut self,
        session: SessionId,
        input: CreateSession,
    ) -> Result<(), AppError> {
        input.validate().map_err(|_| AppError::InvalidRequest)?;
        if let Some((original_session, original_input)) =
            self.session_creations.get(&input.idempotency_key)
        {
            return if &session == original_session && &input == original_input {
                Ok(())
            } else {
                Err(AppError::IdempotencyConflict)
            };
        }
        if !self.create_session(session.clone()) {
            return Err(AppError::IdempotencyConflict);
        }
        self.session_creations
            .insert(input.idempotency_key.clone(), (session, input));
        Ok(())
    }

    pub fn submit_turn(&mut self, input: SubmitTurn) -> Result<TurnId, AppError> {
        self.sessions
            .get_mut(&input.session_id)
            .ok_or(AppError::UnknownSession)?
            .submit(input)
    }

    /// 在同一应用协调临界区提交新 Turn，持久化失败时保持原队列状态。
    pub fn submit_turn_with<E>(
        &mut self,
        input: SubmitTurn,
        persist: impl FnOnce(&TurnId, &SubmitTurn) -> Result<(), E>,
    ) -> Result<TurnId, E>
    where
        E: From<AppError>,
    {
        self.sessions
            .get_mut(&input.session_id)
            .ok_or(AppError::UnknownSession)?
            .submit_with(input, persist)
    }

    /// 接纳前向存储层提供同一事务要提交的初始 Turn 和队首迁移。
    pub fn submit_turn_planned_with<E>(
        &mut self,
        input: SubmitTurn,
        persist: impl FnOnce(&TurnSnapshot, &SubmitTurn, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        self.sessions
            .get_mut(&input.session_id)
            .ok_or(AppError::UnknownSession)?
            .submit_planned_with(input, persist)
    }

    pub fn session(&self, id: &SessionId) -> Option<&SessionCoordinator> {
        self.sessions.get(id)
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    /// 持久删除成功后淘汰缓存的执行槽、队列和创建回执。
    pub fn forget_deleted_session(&mut self, session_id: &SessionId) {
        self.sessions.remove(session_id);
        self.session_creations.retain(|_, (id, _)| id != session_id);
    }

    /// 返回各 Session 的活动执行槽，供本地监督器发现可执行 Turn。
    pub fn active_turns(&self) -> Vec<TurnSnapshot> {
        self.sessions
            .values()
            .filter_map(|session| {
                let turn = session.active_turn()?;
                Some(TurnSnapshot {
                    turn_id: turn.turn_id.clone(),
                    session_id: session.session_id.clone(),
                    state: turn.state,
                    state_version: turn.state_version,
                })
            })
            .collect()
    }

    /// 恢复 Session，重复调用保持幂等。
    pub fn restore_session(&mut self, session_id: SessionId) {
        let _ = self.create_session(session_id);
    }

    /// 将持久化 Turn 恢复到对应 Session 的协调器。
    pub fn restore_turn(
        &mut self,
        session_id: SessionId,
        turn_id: TurnId,
        state: TurnState,
        state_version: i64,
    ) -> Result<(), AppError> {
        self.sessions
            .get_mut(&session_id)
            .ok_or(AppError::UnknownSession)?
            .restore_turn(turn_id, state, state_version)
    }

    pub fn turn(&self, turn_id: &TurnId) -> Option<TurnSnapshot> {
        self.sessions
            .values()
            .find_map(|session| session.turn(turn_id))
    }

    /// 运行时结束一个 Turn 时原子持久化完成和队首接替。
    pub fn finish_turn_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        self.sessions
            .values_mut()
            .find(|session| session.turn(turn_id).is_some())
            .ok_or(AppError::UnknownTurn)?
            .finish_turn_with(turn_id, expected_version, persist)
    }

    /// 执行器跨审批或退出执行槽时，先提交预计状态再更新内存。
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
        self.sessions
            .values_mut()
            .find(|session| session.turn(turn_id).is_some())
            .ok_or(AppError::UnknownTurn)?
            .transition_turn_with(turn_id, expected_version, next, persist)
    }

    pub fn cancel_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError> {
        self.sessions
            .values_mut()
            .find(|session| session.turn(turn_id).is_some())
            .ok_or(AppError::UnknownTurn)?
            .cancel_turn(turn_id, expected_version)
    }

    /// 持久化取消及队首迁移成功后才向原活动 Turn 发出取消信号。
    pub fn cancel_turn_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        self.sessions
            .values_mut()
            .find(|session| session.turn(turn_id).is_some())
            .ok_or(AppError::UnknownTurn)?
            .cancel_with(turn_id, expected_version, persist)
    }

    pub fn resume_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError> {
        self.sessions
            .values_mut()
            .find(|session| session.turn(turn_id).is_some())
            .ok_or(AppError::UnknownTurn)?
            .resume_turn(turn_id, expected_version)
    }

    /// 通过持久事务提交恢复后的状态版本，再提交内存视图。
    pub fn resume_turn_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: impl FnOnce(&TurnTransition) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        self.sessions
            .values_mut()
            .find(|session| session.turn(turn_id).is_some())
            .ok_or(AppError::UnknownTurn)?
            .resume_with(turn_id, expected_version, persist)
    }
}

impl agent_service_contracts::ApplicationSource for AppState {
    fn source_id(&self) -> Option<agent_service_contracts::AppSourceId> {
        Some(self.source.clone())
    }
}
