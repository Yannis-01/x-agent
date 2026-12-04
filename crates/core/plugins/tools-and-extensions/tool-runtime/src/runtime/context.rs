//! One bounded data collector; no message-role or external persistence policy.
use super::{owner::ToolRuntimeLimits, schema::within_limits};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tool_execution_contracts::ToolRuntimeError;

struct State {
    sealed: bool,
    values: Vec<Value>,
    bytes: usize,
}
pub(super) struct ContextCollector {
    entries: usize,
    bytes: usize,
    depth: usize,
    state: Mutex<State>,
}
impl ContextCollector {
    pub(super) fn new(limits: &ToolRuntimeLimits) -> Arc<Self> {
        Arc::new(Self {
            entries: limits.max_context_entries.get(),
            bytes: limits.max_context_bytes.get(),
            depth: limits.max_json_depth.get(),
            state: Mutex::new(State {
                sealed: false,
                values: Vec::new(),
                bytes: 0,
            }),
        })
    }
    pub(super) fn append(&self, values: Vec<Value>) -> Result<(), ToolRuntimeError> {
        // Validate a complete batch before mutating state. Exact JSON value
        // bytes are summed; container overhead is bounded by the entry limit.
        if values.len() > self.entries {
            return Err(ToolRuntimeError::Unavailable);
        }
        let mut bytes = 0usize;
        for value in &values {
            if !within_limits(value, self.bytes, self.depth) {
                return Err(ToolRuntimeError::Unavailable);
            }
            bytes = bytes
                .checked_add(
                    serde_json::to_vec(value)
                        .map_err(|_| ToolRuntimeError::Unavailable)?
                        .len(),
                )
                .filter(|n| *n <= self.bytes)
                .ok_or(ToolRuntimeError::Unavailable)?;
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        if state.sealed
            || state
                .values
                .len()
                .checked_add(values.len())
                .is_none_or(|n| n > self.entries)
            || state
                .bytes
                .checked_add(bytes)
                .is_none_or(|n| n > self.bytes)
        {
            return Err(ToolRuntimeError::Unavailable);
        }
        state.bytes += bytes;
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
