//! One data collector; no message-role or external persistence policy.
//! Size is unbounded, matching the reference implementations. Depth is still
//! checked so the recursive walk cannot overflow the stack.
use super::{owner::ToolRuntimeLimits, schema::within_depth};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tool_execution_contracts::ToolRuntimeError;

struct State {
    sealed: bool,
    values: Vec<Value>,
}
pub(super) struct ContextCollector {
    depth: usize,
    state: Mutex<State>,
}
impl ContextCollector {
    pub(super) fn new(limits: &ToolRuntimeLimits) -> Arc<Self> {
        Arc::new(Self {
            depth: limits.max_json_depth.get(),
            state: Mutex::new(State {
                sealed: false,
                values: Vec::new(),
            }),
        })
    }
    pub(super) fn append(&self, values: Vec<Value>) -> Result<(), ToolRuntimeError> {
        // Validate the complete batch before mutating state.
        if values.iter().any(|value| !within_depth(value, self.depth)) {
            return Err(ToolRuntimeError::Unavailable);
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        if state.sealed {
            return Err(ToolRuntimeError::Unavailable);
        }
        state.values.extend(values);
        Ok(())
    }
    pub(super) fn seal(&self) -> Vec<Value> {
        let Ok(mut state) = self.state.lock() else {
            return Vec::new();
        };
        state.sealed = true;
        std::mem::take(&mut state.values)
    }
}
