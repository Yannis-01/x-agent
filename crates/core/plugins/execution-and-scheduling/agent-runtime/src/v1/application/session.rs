//! 单个 Session 的串行 Turn 协调器。

use crate::v1::agent_loop::TurnMachine;
use crate::v1::application::{AppError, SESSION_QUEUE_LIMIT, TurnSnapshot, TurnTransition};
use core_contracts::{Budget, KernelError};
use core_contracts::{IdempotencyKey, SessionId, SubmitTurn, TurnId, TurnState};
use std::collections::{HashMap, VecDeque};

mod lifecycle;

#[derive(Debug)]
struct QueueEntry {
    // 持久请求内容由存储层管理，队列只保存身份和乐观并发版本。
    turn_id: TurnId,
    state_version: i64,
}

#[derive(Debug)]
struct SeenRequest {
    request: SubmitTurn,
    receipt: TurnSnapshot,
}

#[derive(Debug)]
pub struct SessionCoordinator {
    pub session_id: SessionId,
    active: Option<TurnMachine>,
    queue: VecDeque<QueueEntry>,
    seen_idempotency: HashMap<IdempotencyKey, SeenRequest>,
    completed: HashMap<TurnId, TurnSnapshot>,
    next_turn: u64,
    queue_limit: usize,
}

impl SessionCoordinator {
    /// 创建一个 Session 对应的空串行协调器。
    pub fn new(session_id: SessionId) -> Self {
        Self::with_queue_limit(session_id, SESSION_QUEUE_LIMIT)
    }

    pub(crate) fn with_queue_limit(session_id: SessionId, queue_limit: usize) -> Self {
        Self {
            session_id,
            active: None,
            queue: VecDeque::new(),
            seen_idempotency: HashMap::new(),
            completed: HashMap::new(),
            next_turn: 0,
            queue_limit,
        }
    }

    pub fn submit(&mut self, request: SubmitTurn) -> Result<TurnId, AppError> {
        self.submit_with(request, |_, _| Ok(()))
    }

    /// 新请求先提交持久事实，成功后才移动队列并登记幂等键。
    pub(crate) fn submit_with<E>(
        &mut self,
        request: SubmitTurn,
        persist: impl FnOnce(&TurnId, &SubmitTurn) -> Result<(), E>,
    ) -> Result<TurnId, E>
    where
        E: From<AppError>,
    {
        self.submit_planned_with(request, |turn, request, _| persist(&turn.turn_id, request))
            .map(|receipt| receipt.turn_id)
    }

    pub(crate) fn submit_planned_with<E>(
        &mut self,
        request: SubmitTurn,
        persist: impl FnOnce(&TurnSnapshot, &SubmitTurn, Option<&TurnTransition>) -> Result<(), E>,
    ) -> Result<TurnSnapshot, E>
    where
        E: From<AppError>,
    {
        request.validate().map_err(|_| AppError::InvalidRequest)?;
        if request.session_id != self.session_id {
            return Err(AppError::InvalidRequest.into());
        }
        if let Some(existing) = self.seen_idempotency.get(&request.idempotency_key) {
            if existing.request == request {
                return Ok(existing.receipt.clone());
            }
            return Err(AppError::IdempotencyConflict.into());
        }
        let outstanding = self.queue.len() + usize::from(self.active.is_some());
        if outstanding >= self.queue_limit {
            return Err(AppError::QueueFull.into());
        }
        let next_turn = self
            .next_turn
            .checked_add(1)
            .ok_or(AppError::InvalidRequest)?;
        let turn_id = TurnId::from(format!("{}-turn-{next_turn}", self.session_id));
        let entry = QueueEntry {
            turn_id: turn_id.clone(),
            state_version: 1,
        };
        // 提交前验证队首可启动，提交后只进行不会失败的内存操作。
        let next_active = if self.active.is_none() {
            Some(self.queue.front().unwrap_or(&entry).start()?)
        } else {
            None
        };
        let mut admitted = entry.snapshot(self.session_id.clone());
        let mut promotion = None;
        if let Some(next) = &next_active {
            let running = active_snapshot(next, &self.session_id);
            if next.turn_id == turn_id {
                admitted = running;
            } else if let Some(entry) = self.queue.front() {
                promotion = Some(TurnTransition {
                    before: entry.snapshot(self.session_id.clone()),
                    after: running,
                });
            }
        }
        persist(&admitted, &request, promotion.as_ref())?;
        self.queue.push_back(entry);
        if let Some(turn) = next_active {
            self.queue.pop_front();
            self.active = Some(turn);
        }
        self.next_turn = next_turn;
        self.seen_idempotency.insert(
            request.idempotency_key.clone(),
            SeenRequest {
                request,
                receipt: admitted.clone(),
            },
        );
        Ok(admitted)
    }

    pub fn active_turn(&self) -> Option<&TurnMachine> {
        self.active.as_ref()
    }
    pub fn queued_len(&self) -> usize {
        self.queue.len()
    }

    /// 从持久化恢复一个 Turn。已有同 ID Turn 时保持幂等。
    pub fn restore_turn(
        &mut self,
        turn_id: TurnId,
        state: TurnState,
        state_version: i64,
    ) -> Result<(), AppError> {
        if state_version < 0 {
            return Err(AppError::InvalidRequest);
        }
        if self.turn(&turn_id).is_some() {
            return Ok(());
        }
        // 恢复使用已提交的状态版本；模拟历史迁移会改写客户端的并发令牌。
        let restored_index = turn_id
            .as_str()
            .strip_prefix(&format!("{}-turn-", self.session_id))
            .and_then(|index| index.parse::<u64>().ok());
        match state {
            TurnState::Created => return Err(AppError::InvalidState(state)),
            TurnState::Admitted if state_version == i64::MAX => {
                return Err(KernelError::StateVersionExhausted.into());
            }
            TurnState::Admitted => self.queue.push_back(QueueEntry {
                turn_id,
                state_version,
            }),
            TurnState::Completed | TurnState::Cancelled | TurnState::Failed => {
                self.completed.insert(
                    turn_id.clone(),
                    TurnSnapshot {
                        turn_id,
                        session_id: self.session_id.clone(),
                        state,
                        state_version,
                    },
                );
            }
            _ => {
                if self.active.is_some() {
                    return Err(AppError::InvalidState(state));
                }
                self.active = Some(restore_machine(turn_id, state, state_version));
            }
        }
        self.next_turn = self.next_turn.max(restored_index.unwrap_or(0));
        Ok(())
    }

    pub fn turn(&self, turn_id: &TurnId) -> Option<TurnSnapshot> {
        if let Some(active) = self.active.as_ref().filter(|turn| &turn.turn_id == turn_id) {
            return Some(active_snapshot(active, &self.session_id));
        }
        if let Some(entry) = self.queue.iter().find(|entry| &entry.turn_id == turn_id) {
            return Some(entry.snapshot(self.session_id.clone()));
        }
        self.completed.get(turn_id).cloned()
    }

    fn start_next_if_idle(&mut self) -> Result<(), AppError> {
        if self.active.is_some() {
            return Ok(());
        }
        let Some(entry) = self.queue.front() else {
            return Ok(());
        };
        let turn = entry.start()?;
        self.queue.pop_front();
        self.active = Some(turn);
        Ok(())
    }
}

impl QueueEntry {
    fn snapshot(&self, session_id: SessionId) -> TurnSnapshot {
        TurnSnapshot {
            turn_id: self.turn_id.clone(),
            session_id,
            state: TurnState::Admitted,
            state_version: self.state_version,
        }
    }

    fn start(&self) -> Result<TurnMachine, AppError> {
        let mut turn = restore_machine(
            self.turn_id.clone(),
            TurnState::Admitted,
            self.state_version,
        );
        turn.transition(TurnState::Running)?;
        Ok(turn)
    }
}

fn active_snapshot(turn: &TurnMachine, session: &SessionId) -> TurnSnapshot {
    TurnSnapshot {
        turn_id: turn.turn_id.clone(),
        session_id: session.clone(),
        state: turn.state,
        state_version: turn.state_version,
    }
}

fn restore_machine(turn_id: TurnId, state: TurnState, state_version: i64) -> TurnMachine {
    let mut turn = TurnMachine::new(turn_id, Budget::new(100, 32));
    turn.state = state;
    turn.state_version = state_version;
    turn
}
