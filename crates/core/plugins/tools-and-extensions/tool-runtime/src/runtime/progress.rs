//! Per-invocation progress with depth-only validation. No per-channel task or
//! domain stream policy.
use super::{owner::ToolRuntimeLimits, schema::within_depth};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};
use tool_execution_contracts::{ToolProgress, ToolRuntimeError};

#[derive(Clone, Default)]
struct Channel {
    reports: u64,
    bytes: u64,
    pending: Option<Value>,
    since_emit: u64,
    tail: VecDeque<(Value, usize)>,
    tail_bytes: usize,
    omitted: u64,
    last_emit: Option<Instant>,
}
impl Channel {
    fn snapshot(&self, channel: String) -> ToolProgress {
        ToolProgress {
            channel,
            delta: self.pending.clone().expect("pending progress"),
            reports: self.reports,
            serialized_bytes: self.bytes,
            coalesced: self.since_emit - 1,
            tail: self.tail.iter().map(|(v, _)| v.clone()).collect(),
            tail_omitted: self.omitted,
        }
    }
}
struct State {
    sealed: bool,
    next_sequence: Option<u64>,
    channels: BTreeMap<String, Channel>,
}
fn sequence(state: &mut State, reserved: u64) -> Result<u64, ToolRuntimeError> {
    let next = state
        .next_sequence
        .filter(|next| *next <= u64::MAX - reserved)
        .ok_or(ToolRuntimeError::Unavailable)?;
    state.next_sequence = next.checked_add(1);
    Ok(next)
}
pub(super) struct ProgressCollector {
    depth: usize,
    interval: Duration,
    state: Mutex<State>,
}
impl ProgressCollector {
    pub(super) fn new(limits: &ToolRuntimeLimits) -> Self {
        Self {
            depth: limits.max_json_depth.get(),
            interval: limits.progress_interval,
            state: Mutex::new(State {
                sealed: false,
                next_sequence: Some(1),
                channels: BTreeMap::new(),
            }),
        }
    }
    pub(super) fn accept(
        &self,
        name: String,
        delta: Value,
        now: Instant,
    ) -> Result<Option<(u64, ToolProgress)>, ToolRuntimeError> {
        if name.is_empty() || !within_depth(&delta, self.depth) {
            return Err(ToolRuntimeError::Unavailable);
        }
        let bytes = serde_json::to_vec(&delta)
            .map_err(|_| ToolRuntimeError::Unavailable)?
            .len();
        let mut state = self
            .state
            .lock()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        if state.sealed {
            return Err(ToolRuntimeError::Unavailable);
        }
        // Work on a complete private candidate; arithmetic/limits cannot leave
        // partially accepted counters, tail values or new channel allocation.
        let mut channel = state.channels.get(&name).cloned().unwrap_or_default();
        channel.reports = channel
            .reports
            .checked_add(1)
            .ok_or(ToolRuntimeError::Unavailable)?;
        channel.bytes = channel
            .bytes
            .checked_add(u64::try_from(bytes).map_err(|_| ToolRuntimeError::Unavailable)?)
            .ok_or(ToolRuntimeError::Unavailable)?;
        channel.since_emit = channel
            .since_emit
            .checked_add(1)
            .ok_or(ToolRuntimeError::Unavailable)?;
        channel.tail_bytes = channel
            .tail_bytes
            .checked_add(bytes)
            .ok_or(ToolRuntimeError::Unavailable)?;
        channel.tail.push_back((delta.clone(), bytes));
        channel.pending = Some(delta);
        let published = if channel
            .last_emit
            .is_none_or(|last| now.saturating_duration_since(last) >= self.interval)
        {
            let seq = sequence(&mut state, 2)?; // Always leave failure + result space.
            let data = channel.snapshot(name.clone());
            channel.last_emit = Some(now);
            channel.since_emit = 0;
            channel.pending = None;
            Some((seq, data))
        } else {
            None
        };
        state.channels.insert(name, channel);
        Ok(published)
    }
    pub(super) fn control_sequence(&self) -> u64 {
        // No user callback runs under this mutex. Poison recovery preserves the
        // sequence state, and progress cannot consume the reserved final slots.
        sequence(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()), 1)
            .expect("at most running and one failure, with terminal space reserved")
    }
    pub(super) fn result_sequence(&self) -> u64 {
        sequence(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()), 0)
            .expect("one final result sequence reserved")
    }
    pub(super) fn seal(&self) -> Vec<(u64, ToolProgress)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.sealed {
            return Vec::new();
        }
        state.sealed = true;
        let channels = std::mem::take(&mut state.channels);
        channels
            .into_iter()
            .filter_map(|(name, channel)| {
                channel.pending.as_ref()?;
                sequence(&mut state, 2)
                    .ok()
                    .map(|seq| (seq, channel.snapshot(name)))
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/progress.rs"]
mod tests;
