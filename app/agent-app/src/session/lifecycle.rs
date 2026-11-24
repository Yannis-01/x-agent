//! Turn 生命周期和先提交后发布的协议。

use super::*;

impl SessionCoordinator {
    pub fn finish_active(&mut self) -> Result<Option<TurnId>, AppError> {
        self.finish_active_with(|_, _| Ok(()))
    }

    /// 完成事实与后续 Turn 接替必须一起提交，再释放运行槽。
    fn finish_active_with<E>(
        &mut self,
        persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<Option<TurnId>, E>
    where
        E: From<AppError>,
    {
        let Some(active) = self.active.as_ref() else {
            return Ok(None);
        };
        let before = active_snapshot(active, &self.session_id);
        let path: &[TurnState] = match before.state {
            TurnState::Running => &[TurnState::Committing, TurnState::Completed],
            state if !state.is_terminal() => &[TurnState::Completed],
            _ => return Ok(self.retire_active()?),
        };
        let transition = TurnTransition {
            after: preview(&before, path)?,
            before,
        };
        let promotion = self.pending_activation()?;
        persist(&transition, promotion.as_ref())?;
        if let Some(active) = self.active.as_mut() {
            active.state = transition.after.state;
            active.state_version = transition.after.state_version;
        }
        Ok(self.retire_active()?)
    }

    pub(crate) fn finish_turn_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        let before = self.checked_turn(turn_id, expected_version)?;
        if !self
            .active
            .as_ref()
            .is_some_and(|turn| &turn.turn_id == turn_id)
        {
            return Err(AppError::InvalidState(before.state).into());
        }
        self.finish_active_with(persist)?;
        self.turn(turn_id)
            .ok_or_else(|| AppError::UnknownTurn.into())
    }

    pub(crate) fn transition_turn_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        next: TurnState,
        persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        let before = self.checked_turn(turn_id, expected_version)?;
        let Some(active) = self.active.as_ref().filter(|turn| &turn.turn_id == turn_id) else {
            return Err(AppError::InvalidState(before.state).into());
        };
        if !matches!(
            (before.state, next),
            (
                TurnState::Running,
                TurnState::WaitingApproval
                    | TurnState::Failed
                    | TurnState::Suspended
                    | TurnState::Reconcile
            ) | (
                TurnState::WaitingApproval,
                TurnState::Running | TurnState::Suspended
            ) | (TurnState::Reconcile, TurnState::Failed)
                | (TurnState::Suspended, TurnState::WaitingApproval)
        ) {
            return Err(AppError::InvalidState(active.state).into());
        }
        let transition = TurnTransition {
            after: preview(&before, &[next])?,
            before,
        };
        let promotion = if next.is_terminal() {
            self.pending_activation()?
        } else {
            None
        };
        persist(&transition, promotion.as_ref())?;
        if let Some(active) = self.active.as_mut() {
            active.state = transition.after.state;
            active.state_version = transition.after.state_version;
        }
        if next.is_terminal() {
            self.retire_active()?;
        }
        Ok(transition.after)
    }

    pub fn cancel_active(&mut self) -> Result<Option<TurnId>, AppError> {
        let Some(active) = self.active.as_mut() else {
            return Ok(None);
        };
        if !active.state.is_terminal() {
            active.transition(TurnState::Cancelled)?;
        }
        active.cancel();
        self.retire_active()
    }

    fn retire_active(&mut self) -> Result<Option<TurnId>, AppError> {
        let Some(active) = self.active.take() else {
            return Ok(None);
        };
        let turn_id = active.turn_id;
        self.completed.insert(
            turn_id.clone(),
            TurnSnapshot {
                turn_id: turn_id.clone(),
                session_id: self.session_id.clone(),
                state: active.state,
                state_version: active.state_version,
            },
        );
        self.start_next_if_idle()?;
        Ok(Some(turn_id))
    }

    pub fn cancel_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError> {
        self.cancel_with(turn_id, expected_version, |_, _| Ok(()))
    }

    pub(crate) fn cancel_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: impl FnOnce(&TurnTransition, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        let current = self.checked_turn(turn_id, expected_version)?;
        if current.state.is_terminal() {
            // 即使已经终止，也要绑定该取消请求的幂等回执。
            let unchanged = TurnTransition {
                before: current.clone(),
                after: current.clone(),
            };
            persist(&unchanged, None)?;
            return Ok(current);
        }
        let active = self
            .active
            .as_ref()
            .is_some_and(|turn| &turn.turn_id == turn_id);
        let after = if active {
            preview(&current, &[TurnState::Cancelled])?
        } else {
            TurnSnapshot {
                state: TurnState::Cancelled,
                state_version: current
                    .state_version
                    .checked_add(1)
                    .ok_or(AppError::Kernel(KernelError::StateVersionExhausted))?,
                ..current.clone()
            }
        };
        let activation = if active {
            self.pending_activation()?
        } else {
            None
        };
        let transition = TurnTransition {
            before: current,
            after,
        };
        persist(&transition, activation.as_ref())?;
        if active {
            self.cancel_active()?;
        } else if let Some(position) = self
            .queue
            .iter()
            .position(|entry| &entry.turn_id == turn_id)
        {
            self.queue.remove(position);
            self.completed
                .insert(turn_id.clone(), transition.after.clone());
        }
        Ok(transition.after)
    }

    pub fn resume_turn(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError> {
        self.resume_with(turn_id, expected_version, |_| Ok(()))
    }

    pub(crate) fn resume_with<E>(
        &mut self,
        turn_id: &TurnId,
        expected_version: i64,
        persist: impl FnOnce(&TurnTransition) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        let current = self.checked_turn(turn_id, expected_version)?;
        if !current.state.can_recover() {
            return Err(AppError::InvalidState(current.state).into());
        }
        // 未完成对账时保留 Reconcile，普通恢复请求不能越过该边界。
        const RESUME: &[TurnState] = &[TurnState::Recovering, TurnState::Running];
        let transition = TurnTransition {
            before: current.clone(),
            after: preview(&current, RESUME)?,
        };
        match current.state {
            TurnState::Suspended => {
                let active = self
                    .active
                    .as_mut()
                    .filter(|turn| &turn.turn_id == turn_id)
                    .ok_or(AppError::InvalidState(current.state))?;
                persist(&transition)?;
                // 旧版本可能已领取执行租约。提交恢复后，新版本重新申请租约与取消标记。
                *active = restore_machine(
                    turn_id.clone(),
                    transition.after.state,
                    transition.after.state_version,
                );
            }
            TurnState::Failed if self.active.is_none() && self.queue.is_empty() => {
                let mut turn =
                    restore_machine(turn_id.clone(), current.state, current.state_version);
                turn.transition_path(RESUME).map_err(AppError::from)?;
                persist(&transition)?;
                self.completed.remove(turn_id);
                self.active = Some(turn);
            }
            _ => return Err(AppError::InvalidState(current.state).into()),
        }
        Ok(transition.after)
    }

    fn checked_turn(
        &self,
        turn_id: &TurnId,
        expected_version: i64,
    ) -> Result<TurnSnapshot, AppError> {
        let current = self.turn(turn_id).ok_or(AppError::UnknownTurn)?;
        if current.state_version != expected_version {
            return Err(AppError::VersionConflict {
                expected: expected_version,
                actual: current.state_version,
            });
        }
        Ok(current)
    }

    fn pending_activation(&self) -> Result<Option<TurnTransition>, AppError> {
        self.queue
            .front()
            .map(|entry| {
                Ok(TurnTransition {
                    before: entry.snapshot(self.session_id.clone()),
                    after: active_snapshot(&entry.start()?, &self.session_id),
                })
            })
            .transpose()
    }
}

fn preview(snapshot: &TurnSnapshot, path: &[TurnState]) -> Result<TurnSnapshot, AppError> {
    let mut model = restore_machine(
        snapshot.turn_id.clone(),
        snapshot.state,
        snapshot.state_version,
    );
    model.transition_path(path)?;
    Ok(active_snapshot(&model, &snapshot.session_id))
}
