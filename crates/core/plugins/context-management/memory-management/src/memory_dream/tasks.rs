//! Dream task registry with bounded progress turn window.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

use context_management_contracts::memory::{
    DreamPhase, DreamTaskState, DreamTaskStatus, DreamTurn,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Active and recently finished dream task registry.
pub struct DreamTaskRegistry {
    max_turns: usize,
    tasks: Mutex<HashMap<String, DreamTaskState>>,
}

impl DreamTaskRegistry {
    /// Create a registry with the progress turn window.
    pub fn new(max_turns: usize) -> Self {
        Self {
            max_turns: max_turns.max(1_usize),
            tasks: Mutex::new(HashMap::new()),
        }
    }

    /// Register a new running task.
    pub fn register(&self, operation_id: &str, reviewing_sessions: Vec<String>) -> DreamTaskState {
        let state = DreamTaskState {
            task_type: "dream".into(),
            phase: DreamPhase::Starting,
            files: 0_u32,
            turns: Vec::new(),
            reviewing_sessions,
            status: DreamTaskStatus::Running,
        };
        lock(&self.tasks).insert(operation_id.to_owned(), state.clone());
        state
    }

    /// Update task phase and file count.
    pub fn update_phase(&self, operation_id: &str, phase: DreamPhase, files: u32) {
        if let Some(state) = lock(&self.tasks).get_mut(operation_id) {
            state.phase = phase;
            state.files = files;
        }
    }

    /// Append a turn, keeping at most the configured window.
    pub fn add_turn(&self, operation_id: &str, turn: DreamTurn) {
        if let Some(state) = lock(&self.tasks).get_mut(operation_id) {
            state.turns.push(turn);
            if state.turns.len() > self.max_turns {
                let remove = state.turns.len() - self.max_turns;
                state.turns.drain(0..remove);
            }
        }
    }

    /// Snapshot one task.
    pub fn get(&self, operation_id: &str) -> Option<DreamTaskState> {
        lock(&self.tasks).get(operation_id).cloned()
    }

    /// Finish and deregister one task, returning its final state.
    pub fn finish(&self, operation_id: &str, status: DreamTaskStatus) -> Option<DreamTaskState> {
        let mut tasks = lock(&self.tasks);
        let mut state = tasks.remove(operation_id)?;
        state.status = status;
        Some(state)
    }

    /// Number of active (non-finished) tasks.
    pub fn active_count(&self) -> usize {
        lock(&self.tasks).len()
    }
}
