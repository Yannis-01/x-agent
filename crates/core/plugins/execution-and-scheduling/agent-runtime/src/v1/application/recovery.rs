//! 在写入应用状态前验证完整的恢复批次。

use crate::v1::application::{AppError, AppState};
use agent_runtime_contracts::recovery::{
    RecoveryAction, RecoveryError, RecoveryPlan, RecoveryTarget, StartupState,
};
use core_contracts::{SessionId, TurnId, TurnState};
use std::collections::{HashMap, HashSet};

#[derive(Eq, PartialEq)]
pub(crate) struct TurnRestore<'a> {
    session_id: &'a str,
    turn_id: &'a str,
    state: TurnState,
    version: i64,
}

impl<'a> From<&'a RecoveryAction> for TurnRestore<'a> {
    fn from(action: &'a RecoveryAction) -> Self {
        let (turn_id, session_id, version, state) = match action {
            RecoveryAction::Resume {
                turn_id,
                session_id,
                state_version,
            } => (turn_id, session_id, state_version, TurnState::Running),
            RecoveryAction::Reconcile {
                turn_id,
                session_id,
                state_version,
            } => (turn_id, session_id, state_version, TurnState::Reconcile),
            RecoveryAction::AwaitApproval {
                turn_id,
                session_id,
                state_version,
            } => (
                turn_id,
                session_id,
                state_version,
                TurnState::WaitingApproval,
            ),
            RecoveryAction::Suspend {
                turn_id,
                session_id,
                state_version,
            } => (turn_id, session_id, state_version, TurnState::Suspended),
        };
        Self {
            session_id,
            turn_id,
            state,
            version: *version,
        }
    }
}

impl TurnRestore<'_> {
    pub(crate) fn apply(&self, app: &mut AppState) -> Result<(), RecoveryError> {
        app.restore_turn(
            SessionId::from(self.session_id),
            TurnId::from(self.turn_id),
            self.state,
            self.version,
        )
        .map_err(RecoveryError::Application)
    }
}

pub(crate) fn validate_plan<'a>(
    plan: &'a RecoveryPlan,
    persisted_sessions: &[String],
    app: &AppState,
) -> Result<Vec<TurnRestore<'a>>, RecoveryError> {
    let persisted_sessions: HashSet<_> = persisted_sessions.iter().map(String::as_str).collect();
    let actions: Vec<_> = plan.actions.iter().map(TurnRestore::from).collect();
    let mut seen_turns = HashMap::new();
    let mut assigned_sessions = HashSet::new();

    // 同一个独占 AppState 上先校验，再应用，确保失败时任何 Session 都未创建。
    // 全部恢复动作均占用活动槽位，已经应用的同 ID 动作是幂等重试。
    for action in &actions {
        if action.version < 0 || action.turn_id.trim().is_empty() {
            return Err(RecoveryError::Application(AppError::InvalidRequest));
        }
        if !persisted_sessions.contains(action.session_id) {
            return Err(RecoveryError::Application(AppError::UnknownSession));
        }
        if plan.state == StartupState::Maintenance
            && matches!(
                action.state,
                TurnState::Running | TurnState::WaitingApproval
            )
        {
            return Err(RecoveryError::InvalidPlan(
                "maintenance permits suspended or reconciling turns only".to_owned(),
            ));
        }
        if let Some(previous) = seen_turns.insert(action.turn_id, action) {
            if previous != action {
                return Err(RecoveryError::InvalidPlan(format!(
                    "conflicting actions for turn {}",
                    action.turn_id
                )));
            }
            continue;
        }
        let session_id = SessionId::from(action.session_id);
        if let Some(current) = app.turn(&TurnId::from(action.turn_id)) {
            if current.session_id != session_id
                || current.state_version < action.version
                || (current.state_version == action.version && current.state != action.state)
            {
                return Err(RecoveryError::InvalidPlan(format!(
                    "turn {} conflicts with current application state",
                    action.turn_id
                )));
            }
            continue;
        }
        let has_active_turn = app
            .session(&session_id)
            .is_some_and(|session| session.active_turn().is_some());
        if has_active_turn || !assigned_sessions.insert(action.session_id) {
            return Err(RecoveryError::Application(AppError::InvalidState(
                action.state,
            )));
        }
    }
    Ok(actions)
}

impl RecoveryTarget for AppState {
    fn restore_batch(
        &mut self,
        plan: &RecoveryPlan,
        sessions: &[String],
    ) -> Result<usize, RecoveryError> {
        let actions = validate_plan(plan, sessions, self)?;
        for id in sessions {
            self.restore_session(SessionId::from(id.as_str()));
        }
        for action in &actions {
            action.apply(self)?;
        }
        Ok(actions.len())
    }
}
