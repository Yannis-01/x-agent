use super::{Health, increment, lock_error};
use core_contracts::*;
use observability_service_contracts::{ObservationError, OperationCompletion, OperationEnd, OperationEndReceipt, OperationEndRecord, OperationFact, OperationMarkRecord, OperationReference, OperationSnapshot, OperationStartRecord, RecordedOperationState};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::Instant,
};

const WRITING: u8 = 1;
const CLOSING: u8 = 2;
const FINALIZING: u8 = 4;
const ENDED: u8 = 8;
pub(super) struct Slot {
    pub reference: OperationReference,
    start: OperationStartRecord,
    origin: Instant,
    health: Arc<Health>,
    tail: Mutex<Tail>,
    state: AtomicU8,
    requested: OnceLock<OperationCompletion>,
    terminal: OnceLock<OperationEndRecord>,
    published_ordinal: AtomicU64,
    dropped: AtomicU64,
    max_marks: usize,
}
struct Tail {
    marks: VecDeque<OperationMarkRecord>,
    last_ordinal: u64,
    omitted: u64,
}
impl Slot {
    pub fn new(
        reference: OperationReference,
        start: OperationStartRecord,
        origin: Instant,
        health: Arc<Health>,
        max_marks: usize,
    ) -> Result<Self, ObservationError> {
        let mut marks = VecDeque::new();
        marks
            .try_reserve_exact(max_marks)
            .map_err(|_| ObservationError::InvalidLimits)?;
        if marks.capacity() != max_marks {
            return Err(ObservationError::InvalidLimits);
        }
        Ok(Self {
            reference,
            start,
            origin,
            health,
            tail: Mutex::new(Tail {
                marks,
                last_ordinal: 0,
                omitted: 0,
            }),
            state: AtomicU8::new(0),
            requested: OnceLock::new(),
            terminal: OnceLock::new(),
            published_ordinal: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            max_marks,
        })
    }
    pub fn is_closing(&self) -> bool {
        self.state.load(Ordering::Acquire) & CLOSING != 0
    }
    pub fn is_ended(&self) -> bool {
        self.state.load(Ordering::Acquire) & ENDED != 0
    }
    fn acquire_writer(&self) -> Result<Writer<'_>, ObservationError> {
        self.state
            .compare_exchange(0, WRITING, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Writer(self))
            .map_err(|s| {
                if s & CLOSING != 0 {
                    ObservationError::ParentClosed
                } else {
                    ObservationError::Busy
                }
            })
    }
    pub fn mark(&self, fact: OperationFact) -> Result<(), ObservationError> {
        let result = (|| {
            let writer = self.acquire_writer()?;
            let mut tail = self.tail.try_lock().map_err(lock_error)?;
            let ordinal = tail
                .last_ordinal
                .checked_add(1)
                .ok_or(ObservationError::Exhausted)?;
            if tail.marks.len() == self.max_marks {
                tail.marks.pop_front();
                tail.omitted = tail.omitted.saturating_add(1);
                increment(&self.health.marks_omitted);
            }
            tail.marks.push_back(OperationMarkRecord {
                ordinal,
                at: self.origin.elapsed(),
                fact,
            });
            tail.last_ordinal = ordinal;
            self.published_ordinal.store(ordinal, Ordering::Release);
            drop(tail);
            drop(writer);
            Ok(())
        })();
        if result.is_err() {
            increment(&self.dropped);
        }
        result
    }
    fn finalize(&self) {
        // Single attempt: another active marker/finisher owns the remaining
        // work. No index/tail lock, capacity, sequence, worker or spin wait.
        if self
            .state
            .compare_exchange(
                CLOSING,
                CLOSING | FINALIZING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            let at = self.origin.elapsed();
            let completion = *self
                .requested
                .get()
                .expect("closing always follows a reserved completion");
            let _ = self.terminal.set(OperationEndRecord {
                at,
                elapsed: at.saturating_sub(self.start.at),
                last_mark_ordinal: self.published_ordinal.load(Ordering::Acquire),
                completion,
            });
            self.health.active.fetch_sub(1, Ordering::AcqRel);
            self.state.store(CLOSING | ENDED, Ordering::Release);
        }
    }
    pub fn snapshot(&self) -> Result<OperationSnapshot, ObservationError> {
        let tail = self.tail.try_lock().map_err(lock_error)?;
        let marks = tail.marks.iter().copied().collect();
        let marks_omitted = tail.omitted;
        // End is published independently of the query's tail read lock.
        let end = self.terminal.get().copied();
        let state = if end.is_some() {
            RecordedOperationState::Ended
        } else if self.is_closing() {
            RecordedOperationState::Finishing
        } else {
            RecordedOperationState::Active
        };
        Ok(OperationSnapshot {
            reference: self.reference.clone(),
            start: self.start.clone(),
            state,
            marks,
            marks_omitted,
            marks_dropped: self.dropped.load(Ordering::Relaxed),
            end,
        })
    }
}
impl OperationEnd for Slot {
    fn end(&self, completion: OperationCompletion) -> OperationEndReceipt {
        if self.requested.set(completion).is_err() {
            return OperationEndReceipt::AlreadyEnded;
        }
        self.state.fetch_or(CLOSING, Ordering::AcqRel);
        self.finalize();
        if self.terminal.get().is_some() {
            OperationEndReceipt::Ended
        } else {
            OperationEndReceipt::Finishing
        }
    }
}
struct Writer<'a>(&'a Slot);
impl Drop for Writer<'_> {
    fn drop(&mut self) {
        self.0.state.fetch_and(!WRITING, Ordering::AcqRel);
        self.0.finalize();
    }
}

#[cfg(test)]
#[path = "../../tests/unit/operations/slot.rs"]
mod tests;
