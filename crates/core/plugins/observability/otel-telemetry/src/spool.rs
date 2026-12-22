//! Process-local producer and per-destination consumers of the persistent OTLP
//! outbox. Only wakeups are coalesced. The authoritative cursor is in SQLite.
mod db;
mod lease;
mod recovery;

use crate::{
    diagnostics::Diagnostics,
    export::{Delivery, Destination, Routes},
    wire::Span,
};
use db::Db;
use prost::Message;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, watch},
    task::spawn_blocking,
    time,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Route = [u8; 32];

#[derive(Clone, Copy)]
struct Keys {
    traces: Option<Route>,
    metrics: Option<Route>,
    logs: Option<Route>,
}

impl From<&Routes> for Keys {
    fn from(routes: &Routes) -> Self {
        Self {
            traces: routes.traces.as_ref().map(|d| d.route),
            metrics: routes.metrics.as_ref().map(|d| d.route),
            logs: routes.logs.as_ref().map(|d| d.route),
        }
    }
}

#[derive(Default)]
pub(crate) struct Batch {
    pub logs: Vec<opentelemetry_proto::tonic::logs::v1::LogRecord>,
    starts: Vec<Span>,
    finished: Vec<Vec<Span>>,
    bytes: usize,
}

impl Batch {
    pub fn open(&mut self, span: Span) {
        self.starts.push(span);
    }

    pub fn finish(&mut self, span: Span) {
        // A single run end can close 128 children. Split the wire requests
        // even when the projector cannot flush until that event returns.
        if self.finished.is_empty() || self.frame_full() {
            self.finished.push(Vec::new());
            self.bytes = 0;
        }
        self.bytes += span.encoded_len();
        self.finished.last_mut().unwrap().push(span);
    }

    fn frame_full(&self) -> bool {
        self.finished.last().is_some_and(|frame| frame.len() >= 64) || self.bytes >= 4 * 1024 * 1024
    }

    pub fn full(&self) -> bool {
        self.logs.len() >= 64
            || self.starts.len() >= 128
            || self.finished.len() > 1
            || self.frame_full()
    }

    pub fn empty(&self) -> bool {
        self.logs.is_empty() && self.starts.is_empty() && self.finished.is_empty()
    }
}

enum Head {
    Empty,
    Wait(Duration),
    Batch(i64, Vec<u8>),
}

// Cancellation (e.g. the three-second drain timeout) can bypass close().
// Keep a potential final WAL checkpoint off the async executor in that case.
struct ConnectionGuard(Option<Db>);

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if let Some(db) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn_blocking(move || drop(db));
        }
    }
}

#[derive(Clone)]
pub(crate) struct Store {
    db: Arc<Mutex<ConnectionGuard>>,
    stats: Arc<Diagnostics>,
}

impl Store {
    pub async fn open(dir: PathBuf, keys_from: &Routes, stats: Arc<Diagnostics>) -> Option<Self> {
        let keys = Keys::from(keys_from);
        let counters = stats.clone();
        match spawn_blocking(move || Db::open(dir, keys, counters)).await {
            Ok(Ok(db)) => Some(Self {
                db: Arc::new(Mutex::new(ConnectionGuard(Some(db)))),
                stats,
            }),
            _ => {
                stats.storage_failures.inc();
                tracing::warn!(target:crate::LOG_TARGET,"OTel storage unavailable, using memory queues");
                None
            }
        }
    }

    async fn call<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Option<T> {
        // Queue for the connection asynchronously, before occupying a blocking thread.
        let mut db = self.db.clone().lock_owned().await;
        match spawn_blocking(move || action(db.0.as_mut().ok_or("store closed")?)).await {
            Ok(Ok(value)) => Some(value),
            _ => {
                self.stats.storage_failures.inc();
                None
            }
        }
    }

    pub fn writer(&self) -> (Writer, watch::Receiver<()>) {
        let (notify, changed) = watch::channel(());
        (
            Writer {
                store: self.clone(),
                notify,
            },
            changed,
        )
    }

    pub async fn deliver(&self, routes: Routes, wake: watch::Receiver<()>) {
        tokio::join!(
            self.pump(routes.traces, wake.clone()),
            self.pump(routes.metrics, wake.clone()),
            self.pump(routes.logs, wake),
        );
    }

    async fn pump(&self, destination: Option<Destination>, mut wake: watch::Receiver<()>) {
        let Some(destination) = destination else {
            return;
        };
        let key = destination.route;
        let mut backoff = 1_u64;
        // A fast local collector should not cause a startup burst of thousands
        // of HTTP requests and SQLite acknowledgements on the host runtime.
        let mut next_send = time::Instant::now();
        let mut previous = None;
        loop {
            let wait = match self.call(move |db| db.head(key)).await {
                Some(Head::Empty) => {
                    previous = None;
                    if wake.changed().await.is_err() {
                        break;
                    }
                    continue;
                }
                Some(Head::Wait(delay)) => delay,
                None => Duration::from_secs(1),
                Some(Head::Batch(id, stored)) => {
                    if next_send > time::Instant::now() {
                        time::sleep_until(next_send).await;
                    }
                    next_send = time::Instant::now() + Duration::from_millis(25);
                    // Preserve identical live bytes when retrying in the same process.
                    let bytes = match previous.take() {
                        Some((prior, body)) if prior == id => body,
                        _ => stored,
                    };
                    let delay = Duration::from_secs(backoff)
                        + Duration::from_millis(rand::random_range(0..250));
                    let retry = match destination.deliver(&bytes, &self.stats, delay).await {
                        Delivery::Accepted | Delivery::Rejected => None,
                        Delivery::Retry(delay) => {
                            previous = Some((id, bytes));
                            Some(delay)
                        }
                    };
                    // Retry the local ACK independently. A database busy error
                    // should not turn a confirmed HTTP request into another send.
                    while self
                        .call(move |db| db.settle(key, id, retry))
                        .await
                        .is_none()
                    {
                        if stopped(&mut wake, Duration::from_secs(1)).await {
                            return;
                        }
                    }
                    let Some(delay) = retry else {
                        backoff = 1;
                        continue;
                    };
                    backoff = (backoff * 2).min(60);
                    delay
                }
            };
            // The head may expire or be evicted during a long Retry-After.
            // Recheck its persisted deadline before sending anything.
            if stopped(&mut wake, wait.min(Duration::from_secs(60))).await {
                break;
            }
        }
    }

    pub async fn close(self) {
        // The last connection can checkpoint the WAL on close.
        let db = self.db.lock().await.0.take();
        let _ = spawn_blocking(move || drop(db)).await;
    }
}

async fn stopped(wake: &mut watch::Receiver<()>, wait: Duration) -> bool {
    time::timeout(wait, wake.wait_for(|_| false)).await.is_ok()
}

pub(crate) struct Writer {
    store: Store,
    notify: watch::Sender<()>,
}

impl Writer {
    pub async fn flush(&self, batch: Batch) {
        if !batch.empty() && self.store.call(move |db| db.commit(batch)).await == Some(true) {
            self.notify.send_replace(());
        }
    }

    pub async fn sweep(&self) {
        if self.store.call(|db| db.sweep(false)).await == Some(true) {
            self.notify.send_replace(());
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/spool.rs"]
mod tests;
