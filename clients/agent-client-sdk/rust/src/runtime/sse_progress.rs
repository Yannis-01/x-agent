use super::{EventData, SdkError};
use futures_util::Stream;
use std::{
    collections::VecDeque,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub type CursorEventStream<T> = Pin<Box<dyn Stream<Item = Result<EventFrame<T>, SdkError>> + Send>>;

#[derive(Clone, Debug)]
pub struct SseProgress {
    state: Arc<Mutex<ProgressState>>,
    queue: Arc<Semaphore>,
    active: Arc<AtomicBool>,
}

#[derive(Debug)]
struct ProgressState {
    cursor: Option<String>,
    generation: u64,
    next: u64,
    pending: VecDeque<PendingFrame>,
}

#[derive(Debug)]
struct PendingFrame {
    number: u64,
    cursor: String,
    applied: bool,
    _permit: OwnedSemaphorePermit,
}

impl Default for SseProgress {
    fn default() -> Self {
        Self::new(None)
    }
}

impl SseProgress {
    pub fn new(applied_cursor: Option<String>) -> Self {
        Self {
            state: Arc::new(Mutex::new(ProgressState {
                cursor: applied_cursor,
                generation: 0,
                next: 0,
                pending: VecDeque::new(),
            })),
            queue: Arc::new(Semaphore::new(128)),
            active: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn applied_cursor(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cursor
            .clone()
    }

    pub(super) fn activate(&self) -> Result<ProgressLease, SdkError> {
        self.active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                SdkError::InvalidInput("SSE progress already belongs to an active stream")
            })?;
        self.reset_pending();
        Ok(ProgressLease(self.clone()))
    }

    pub(super) fn reset_pending(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.pending.clear();
        state.generation = state.generation.wrapping_add(1);
    }

    pub(super) async fn delivered(
        &self,
        cursor: Option<String>,
    ) -> Result<Option<FrameAcknowledgement>, SdkError> {
        let Some(cursor) = cursor else {
            return Ok(None);
        };
        let permit = self
            .queue
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| SdkError::Cancelled)?;
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.next = state
            .next
            .checked_add(1)
            .ok_or(SdkError::InvalidInput("SSE frame sequence exhausted"))?;
        let number = state.next;
        state.pending.push_back(PendingFrame {
            number,
            cursor,
            applied: false,
            _permit: permit,
        });
        Ok(Some(FrameAcknowledgement {
            progress: self.clone(),
            generation: state.generation,
            number,
        }))
    }
}

pub(super) struct ProgressLease(SseProgress);

impl Drop for ProgressLease {
    fn drop(&mut self) {
        self.0.reset_pending();
        self.0.active.store(false, Ordering::Release);
    }
}

#[derive(Clone, Debug)]
pub struct FrameAcknowledgement {
    progress: SseProgress,
    generation: u64,
    number: u64,
}

impl FrameAcknowledgement {
    pub fn apply(&self) -> Result<(), SdkError> {
        let mut state = self
            .progress
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.generation != self.generation {
            return Err(SdkError::InvalidInput(
                "SSE acknowledgement belongs to an earlier connection",
            ));
        }
        if let Some(frame) = state
            .pending
            .iter_mut()
            .find(|frame| frame.number == self.number)
        {
            frame.applied = true;
        }
        while state.pending.front().is_some_and(|frame| frame.applied) {
            state.cursor = Some(
                state
                    .pending
                    .pop_front()
                    .ok_or(SdkError::InvalidInput("SSE progress unavailable"))?
                    .cursor,
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct EventFrame<T> {
    pub data: EventData<T>,
    pub event: String,
    pub cursor: Option<String>,
    pub acknowledgement: Option<FrameAcknowledgement>,
}

impl<T> EventFrame<T> {
    pub fn acknowledge(&self) -> Result<(), SdkError> {
        match &self.acknowledgement {
            Some(acknowledgement) => acknowledgement.apply(),
            None => Ok(()),
        }
    }
}
