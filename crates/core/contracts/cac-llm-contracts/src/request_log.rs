//! Private request observation shared by the model plugins.
use core_contracts::SessionId;
use model_access_contracts::inference::{AdapterCall, CallControls, ChunkStream};
use std::{future::Future, sync::Arc};

/// Input before provider encoding. Transport headers are outside this contract.
pub struct RequestInfo<'a> {
    pub session: &'a SessionId,
    pub request: &'a str,
    pub source: &'a str,
    pub agent: Option<&'a str>,
    pub model: &'a str,
    pub call: &'a Arc<AdapterCall>,
    pub controls: &'a CallControls,
}

/// A per-call observer that forwards every chunk to its original consumer.
pub type WrapStream = Box<dyn FnOnce(ChunkStream) -> ChunkStream + Send>;

/// A retry is scheduled before backoff. Start marks a real attempt.
#[derive(Clone, Copy, Debug)]
pub struct RetryDecision {
    pub retry_number: u32,
    pub max_retries: u32,
    pub delay: std::time::Duration,
    pub error_category: core_contracts::ErrorCategory,
}

/// Attempt boundaries below the visible stream, which can hide failed retries.
#[derive(Clone, Copy)]
pub enum AttemptEvent<'a> {
    Start,
    RetryScheduled(RetryDecision),
    /// Headers are known even if the body future is never polled again.
    HttpStatus(u16),
    HttpError(u16, Option<&'a [u8]>),
    /// The retry adapter consumed a timeout before opening another attempt.
    RetryTimeout,
}

pub type AttemptObserver = Arc<dyn Fn(AttemptEvent<'_>) + Send + Sync>;

tokio::task_local! {
    static OBSERVER: AttemptObserver;
}

/// Attach the per-call recorder without hiding the caller's attempt notifications.
/// Forward only scheduling signals, never a response body.
pub fn recording_observer(record: AttemptObserver) -> AttemptObserver {
    let Ok(caller) = OBSERVER.try_with(Arc::clone) else {
        return record;
    };
    Arc::new(move |event| {
        record(event);
        if matches!(event, AttemptEvent::Start | AttemptEvent::RetryScheduled(_)) {
            caller(event);
        }
    })
}

/// Limit notifications to the current call's stream poll.
pub async fn with_attempt_observer<F: Future>(observer: AttemptObserver, future: F) -> F::Output {
    OBSERVER.scope(observer, future).await
}

/// Providers also run without a recorder, including sessionless requests.
pub fn observe_attempt(event: AttemptEvent<'_>) {
    let _ = OBSERVER.try_with(|observe| observe(event));
}
