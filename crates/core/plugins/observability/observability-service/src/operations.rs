//! Bounded local operation facts. Publication and optional export do not own recording.
mod slot;
use core_contracts::*;
use observability_service_contracts::{ObservationError, OperationContext, OperationFact, OperationIssuer, OperationKind, OperationMarkRecord, OperationPage, OperationQuery, OperationRecording, OperationRecordingHealth, OperationReference, OperationRelation, OperationSnapshot, OperationStart, OperationStartDrops, OperationStartRecord, OperationToken};
use observability_service_contracts::OperationRecorder;
use slot::Slot;
use std::{
    collections::VecDeque,
    mem::size_of,
    num::{NonZeroU64, NonZeroUsize},
    sync::{
        Arc, Mutex, TryLockError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};
const ARC_HEADER_BYTES: usize = 2 * size_of::<usize>();

/// Explicit retained-storage and per-query limits. The byte charge includes
/// slot/index storage, Arc allocation allowance, every reserved mark cell and
/// one private admission slot before completed-history replacement commits;
/// allocator bookkeeping, caller-owned query copies and allocator RSS are not
/// an exact portable memory measurement. The implementation ceiling is 64 MiB.
#[derive(Clone, Copy, Debug)]
pub struct OperationRecordLimits {
    pub max_operations: NonZeroUsize,
    pub max_active: NonZeroUsize,
    pub max_marks: NonZeroUsize,
    pub max_query: NonZeroUsize,
    pub max_storage_bytes: NonZeroUsize,
}
impl OperationRecordLimits {
    fn storage_charge(self) -> Option<usize> {
        let n = self.max_operations.get();
        let slot = size_of::<Slot>()
            .checked_add(2 * ARC_HEADER_BYTES)
            .and_then(|v| {
                self.max_marks
                    .get()
                    .checked_mul(size_of::<OperationMarkRecord>())
                    .and_then(|m| v.checked_add(m))
            });
        slot.and_then(|s| n.checked_add(1).and_then(|slots| s.checked_mul(slots)))
            .and_then(|s| {
                n.checked_mul(size_of::<Arc<Slot>>())
                    .and_then(|index| s.checked_add(index))
            })
            .and_then(|s| {
                s.checked_add(
                    size_of::<Core>()
                        + size_of::<Health>()
                        + size_of::<OperationRecordsHost>()
                        + 4 * ARC_HEADER_BYTES,
                )
            })
    }
    fn validate(self) -> Result<(), ObservationError> {
        let n = self.max_operations.get();
        if self.max_active.get() > n
            || self.max_query.get() > n
            || self.max_storage_bytes.get() > 64 * 1024 * 1024
            || self
                .storage_charge()
                .is_none_or(|c| c > self.max_storage_bytes.get())
        {
            return Err(ObservationError::InvalidLimits);
        }
        Ok(())
    }
}

/// The trusted local-recording owner. Keeping only an OperationContext or
/// OperationReference does not retain this owner, its ring or a mark window.
/// `close` rejects new starts; accepted tokens can still publish their end.
pub struct OperationRecordsHost {
    pub(crate) core: Arc<Core>,
}
impl OperationRecordsHost {
    pub fn new(limits: OperationRecordLimits) -> Result<Self, ObservationError> {
        limits.validate()?;
        let mut entries = VecDeque::new();
        entries
            .try_reserve_exact(limits.max_operations.get())
            .map_err(|_| ObservationError::InvalidLimits)?;
        // Refuse unexpected allocator/container rounding rather than retain
        // cells absent from the validated storage charge.
        let extra = entries
            .capacity()
            .saturating_sub(limits.max_operations.get())
            .checked_mul(size_of::<Arc<Slot>>())
            .ok_or(ObservationError::InvalidLimits)?;
        if extra != 0 {
            return Err(ObservationError::InvalidLimits);
        }
        Ok(Self {
            core: Arc::new(Core {
                issuer: OperationIssuer::new(),
                origin: Instant::now(),
                limits,
                health: Arc::new(Health::default()),
                index: Mutex::new(Index {
                    last_id: 0,
                    entries,
                }),
            }),
        })
    }
    pub fn recorder(&self) -> OperationRecorder {
        OperationRecorder::from_shared(self.core.clone())
    }
    pub fn close(&self) {
        self.core.health.closed.store(true, Ordering::Release);
    }
}
impl Drop for OperationRecordsHost {
    fn drop(&mut self) {
        self.close();
    }
}

pub(crate) struct Core {
    issuer: OperationIssuer,
    origin: Instant,
    limits: OperationRecordLimits,
    health: Arc<Health>,
    index: Mutex<Index>,
}
struct Index {
    last_id: u64,
    entries: VecDeque<Arc<Slot>>,
}

#[derive(Default)]
struct Health {
    closed: AtomicBool,
    active: AtomicUsize,
    evicted: AtomicU64,
    marks_omitted: AtomicU64,
    marks_dropped: AtomicU64,
    starts_busy: AtomicU64,
    starts_full: AtomicU64,
    starts_closed: AtomicU64,
    starts_invalid: AtomicU64,
    starts_exhausted: AtomicU64,
    starts_unavailable: AtomicU64,
}
fn increment(counter: &AtomicU64) {
    let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
        Some(v.saturating_add(1))
    });
}
fn lock_error<T>(error: TryLockError<T>) -> ObservationError {
    match error {
        TryLockError::WouldBlock => ObservationError::Busy,
        TryLockError::Poisoned(_) => ObservationError::Unavailable,
    }
}
impl Health {
    fn rejected(&self, error: ObservationError) {
        increment(match error {
            ObservationError::Busy => &self.starts_busy,
            ObservationError::Full => &self.starts_full,
            ObservationError::Closed => &self.starts_closed,
            ObservationError::Exhausted => &self.starts_exhausted,
            ObservationError::ForeignRecorder
            | ObservationError::ParentClosed
            | ObservationError::NotRetained => &self.starts_invalid,
            _ => &self.starts_unavailable,
        });
    }
    fn snapshot(&self, retained: usize) -> OperationRecordingHealth {
        let load = |c: &AtomicU64| c.load(Ordering::Relaxed);
        OperationRecordingHealth {
            closed: self.closed.load(Ordering::Acquire),
            active: self.active.load(Ordering::Acquire),
            retained,
            evicted: load(&self.evicted),
            marks_omitted: load(&self.marks_omitted),
            marks_dropped: load(&self.marks_dropped),
            starts_dropped: OperationStartDrops {
                busy: load(&self.starts_busy),
                full: load(&self.starts_full),
                closed: load(&self.starts_closed),
                invalid_context: load(&self.starts_invalid),
                exhausted: load(&self.starts_exhausted),
                unavailable: load(&self.starts_unavailable),
            },
        }
    }
}
impl Core {
    fn begin_inner(
        &self,
        kind: OperationKind,
        start: OperationStart,
    ) -> Result<OperationToken, ObservationError> {
        if self.health.closed.load(Ordering::Acquire) {
            return Err(ObservationError::Closed);
        }
        let mut index = self.index.try_lock().map_err(lock_error)?;
        if self.health.closed.load(Ordering::Acquire) {
            return Err(ObservationError::Closed);
        }
        let at = self.origin.elapsed();
        let relation = match start {
            OperationStart::Root { reason, link } => {
                if link
                    .as_ref()
                    .is_some_and(|r| !self.issuer.owns_reference(r))
                {
                    return Err(ObservationError::ForeignRecorder);
                }
                OperationRelation::Root { reason, link }
            }
            OperationStart::Child(parent) => {
                if !self.issuer.owns_context(&parent) {
                    return Err(ObservationError::ForeignRecorder);
                }
                let reference = parent.reference();
                let slot = index
                    .entries
                    .iter()
                    .find(|s| s.reference == reference)
                    .ok_or(ObservationError::NotRetained)?;
                if slot.is_closing() {
                    return Err(ObservationError::ParentClosed);
                }
                OperationRelation::Child(reference)
            }
        };
        if self.health.active.load(Ordering::Acquire) >= self.limits.max_active.get() {
            return Err(ObservationError::Full);
        }
        let replacement = if index.entries.len() == self.limits.max_operations.get() {
            Some(
                index
                    .entries
                    .iter()
                    .position(|s| s.is_ended())
                    .ok_or(ObservationError::Full)?,
            )
        } else {
            None
        };
        let id = index
            .last_id
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(ObservationError::Exhausted)?;
        let context = self.issuer.context(id);
        let slot = Arc::new(Slot::new(
            context.reference(),
            OperationStartRecord { kind, relation, at },
            self.origin,
            self.health.clone(),
            self.limits.max_marks.get(),
        )?);
        // No fallible operation follows the mutation; failed admission never
        // removes a previously retained completed operation.
        let removed = replacement.and_then(|position| index.entries.remove(position));
        if removed.is_some() {
            increment(&self.health.evicted);
        }
        index.last_id = id.get();
        self.health.active.fetch_add(1, Ordering::AcqRel);
        index.entries.push_back(slot.clone());
        drop(index);
        drop(removed);
        Ok(OperationToken::new(context, slot))
    }
}
impl OperationRecording for Core {
    fn begin(
        &self,
        kind: OperationKind,
        start: OperationStart,
    ) -> Result<OperationToken, ObservationError> {
        let result = self.begin_inner(kind, start);
        if let Err(error) = &result {
            self.health.rejected(*error);
        }
        result
    }
    fn mark(
        &self,
        context: &OperationContext,
        fact: OperationFact,
    ) -> Result<(), ObservationError> {
        let result = (|| {
            if !self.issuer.owns_context(context) {
                return Err(ObservationError::ForeignRecorder);
            }
            let reference = context.reference();
            let index = self.index.try_lock().map_err(lock_error)?;
            let slot = index
                .entries
                .iter()
                .find(|s| s.reference == reference)
                .cloned()
                .ok_or(ObservationError::NotRetained)?;
            drop(index);
            slot.mark(fact)
        })();
        if result.is_err() {
            increment(&self.health.marks_dropped);
        }
        result
    }
}
impl OperationQuery for Core {
    fn recent(&self, limit: NonZeroUsize) -> Result<OperationPage, ObservationError> {
        if limit.get() > self.limits.max_query.get() {
            return Err(ObservationError::InvalidLimits);
        }
        let index = self.index.try_lock().map_err(lock_error)?;
        let slots: Vec<_> = index
            .entries
            .iter()
            .rev()
            .take(limit.get())
            .cloned()
            .collect();
        let truncated = index.entries.len() > slots.len();
        let health = self.health.snapshot(index.entries.len());
        drop(index);
        let operations = slots
            .iter()
            .map(|s| s.snapshot())
            .collect::<Result<_, _>>()?;
        Ok(OperationPage {
            operations,
            truncated,
            health,
        })
    }
    fn lookup(
        &self,
        reference: &OperationReference,
    ) -> Result<Option<OperationSnapshot>, ObservationError> {
        if !self.issuer.owns_reference(reference) {
            return Err(ObservationError::ForeignRecorder);
        }
        let index = self.index.try_lock().map_err(lock_error)?;
        let slot = index
            .entries
            .iter()
            .find(|s| s.reference == *reference)
            .cloned();
        drop(index);
        slot.map(|s| s.snapshot()).transpose()
    }
    fn health(&self) -> Result<OperationRecordingHealth, ObservationError> {
        let index = self.index.try_lock().map_err(lock_error)?;
        Ok(self.health.snapshot(index.entries.len()))
    }
}

#[cfg(test)]
#[path = "../tests/unit/operations.rs"]
mod tests;
