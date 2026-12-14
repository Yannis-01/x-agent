//! Per-call state, scoped to each poll so concurrent calls cannot share attempts.
use super::{
    projection::{Partial, Snapshot},
    writer::{Entry, Identity, Payload, Queue},
};
use cac_llm_contracts::request_log::{
    AttemptEvent, AttemptObserver, RequestInfo, WrapStream, with_attempt_observer,
};
use core_contracts::ErrorCategory;
use futures_util::StreamExt;
use model_access_contracts::inference::Chunk;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering},
    },
};

struct Attempts {
    queue: Queue,
    dir: PathBuf,
    id: Identity,
    params: Arc<Snapshot>,
    number: AtomicU32,
    active: AtomicBool,
    pending_status: AtomicU16,
}
impl Attempts {
    fn submit(&self, payload: Payload) -> bool {
        self.queue.submit(Entry::new(
            self.dir.clone(),
            self.id.clone(),
            self.number.load(Ordering::Relaxed),
            payload,
        ))
    }
    // Polls are serialized by the stream. Prefer the bounded error body, but
    // settle headers alone if the read was interrupted before it completed.
    fn finish_headers(&self) {
        let status = self.pending_status.swap(0, Ordering::Relaxed);
        if status != 0 && self.active.swap(false, Ordering::Relaxed) {
            self.submit(Payload::Error(status, None));
        }
    }
    fn observe(&self, event: AttemptEvent<'_>) {
        match event {
            AttemptEvent::Start => {
                self.finish_headers();
                self.number.fetch_add(1, Ordering::Relaxed);
                self.active.store(
                    self.submit(Payload::Request(self.params.clone())),
                    Ordering::Relaxed,
                );
            }
            AttemptEvent::HttpStatus(status) => {
                self.pending_status.store(status, Ordering::Relaxed);
            }
            AttemptEvent::HttpError(status, body) => {
                self.pending_status.store(0, Ordering::Relaxed);
                if self.active.swap(false, Ordering::Relaxed) {
                    self.submit(Payload::Error(status, body.map(<[u8]>::to_vec)));
                }
            }
            AttemptEvent::RetryTimeout => {
                self.finish_headers();
                if self.active.swap(false, Ordering::Relaxed) {
                    self.submit(Payload::Abort("timeout", Partial::default()));
                }
            }
        }
    }
}

struct Guard {
    attempts: Arc<Attempts>,
    partial: Partial,
}
impl Guard {
    fn abort(&mut self, reason: &'static str) {
        self.attempts.finish_headers();
        if self.attempts.active.swap(false, Ordering::Relaxed) {
            self.attempts
                .submit(Payload::Abort(reason, std::mem::take(&mut self.partial)));
        }
    }
    fn record(&mut self, chunk: &Chunk) {
        if let Chunk::Finish(result) = chunk {
            if let Err(error) = result {
                self.partial.usage = error.usage.or(self.partial.usage);
                if let Some(status) = error.status_code.filter(|status| *status >= 300) {
                    self.attempts.observe(AttemptEvent::HttpError(
                        status,
                        error.raw_error.as_deref().map(str::as_bytes),
                    ));
                } else if error.category == ErrorCategory::Cancelled {
                    self.abort("user");
                } else if error.category == ErrorCategory::Timeout {
                    self.abort("timeout");
                }
            }
            self.attempts.finish_headers();
            self.attempts.active.store(false, Ordering::Relaxed);
        } else if self.attempts.active.load(Ordering::Relaxed) {
            self.partial.record(chunk);
        }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.abort(if self.attempts.params.call.signal.is_cancelled() {
            "user"
        } else {
            "stream_dropped"
        });
    }
}

pub(crate) fn wrap(info: RequestInfo<'_>, dir: PathBuf, queue: Queue) -> WrapStream {
    let id = Identity {
        session: info.session.to_string(),
        request: info.request.into(),
        source: info.source.into(),
        agent: info.agent.map(str::to_owned),
    };
    let params = Arc::new(Snapshot {
        call: info.call.clone(),
        model: info.model.into(),
        controls: info.controls.clone(),
    });
    Box::new(move |mut source| {
        Box::pin(async_stream::stream! {
            let attempts = Arc::new(Attempts {
                queue, dir, id, params,
                number: AtomicU32::new(0),
                active: AtomicBool::new(false),
                pending_status: AtomicU16::new(0),
            });
            let mut guard = Guard { attempts: attempts.clone(), partial: Partial::default() };
            let observer: AttemptObserver = Arc::new(move |event| attempts.observe(event));
            while let Some(chunk) = with_attempt_observer(observer.clone(), source.next()).await {
                guard.record(&chunk);
                yield chunk;
            }
        })
    })
}
