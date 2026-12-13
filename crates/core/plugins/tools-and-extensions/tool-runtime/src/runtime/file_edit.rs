//! File changes a tool body reports for one invocation.
//!
//! A report is kept only when the call completes, so the sealed list means each
//! change was committed by this call. The Runtime adds no product ceiling:
//! how many files one call may change is the tool's own decision.

use std::sync::{Arc, Mutex};
use tool_execution_contracts::ToolFileEdit;

#[derive(Default)]
struct State {
    sealed: bool,
    edits: Vec<ToolFileEdit>,
}

#[derive(Clone, Default)]
pub(super) struct FileEditCollector {
    state: Arc<Mutex<State>>,
}

impl FileEditCollector {
    /// Accept one report. `None` means the result is already sealed; `Some`
    /// says whether the report was valid and has been kept.
    pub(super) fn accept(&self, edit: ToolFileEdit) -> Option<bool> {
        if edit.path().is_empty() {
            return Some(false);
        }
        let mut state = self.state.lock().ok()?;
        if state.sealed {
            return None;
        }
        state.edits.push(edit);
        Some(true)
    }

    pub(super) fn seal(&self) -> Vec<ToolFileEdit> {
        let Ok(mut state) = self.state.lock() else {
            return Vec::new();
        };
        state.sealed = true;
        std::mem::take(&mut state.edits)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/file_edit.rs"]
mod tests;
