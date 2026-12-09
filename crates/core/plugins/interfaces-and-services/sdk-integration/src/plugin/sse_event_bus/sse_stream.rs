use super::{SseEventBusService, encode, routing::EventRouting};
use agent_event_journal::{EventJournal, EventView, JournalError, JournalRecord};
use axum::response::sse::{Event as SseEvent, Sse};
use futures_util::{Future, FutureExt, Stream, stream};
use std::{collections::VecDeque, io, pin::Pin, sync::Arc, time::Duration};
use tokio::time::{Instant, interval_at};

pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 15_000;
pub type Termination = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Default)]
pub struct SseStreamOptions {
    pub routing: EventRouting,
    pub after: Option<u64>,
    pub heartbeat_interval: Option<Duration>,
    pub termination: Option<Termination>,
    pub admission: Option<core_contracts::sse_event::EventRegistration>,
}

pub fn create_instance_sse_stream(
    bus: SseEventBusService,
    options: SseStreamOptions,
) -> Sse<impl Stream<Item = Result<SseEvent, io::Error>>> {
    Sse::new(open_stream(bus, options, false))
}

pub fn create_global_sse_stream(
    bus: SseEventBusService,
    options: SseStreamOptions,
) -> Sse<impl Stream<Item = Result<SseEvent, io::Error>>> {
    Sse::new(open_stream(bus, options, true))
}

struct SseStreamState {
    _observation: Option<core_contracts::sse_event::EventRegistration>,
    bus: SseEventBusService,
    journal: Arc<EventJournal>,
    view: EventView,
    position: u64,
    scanned: u64,
    initial_watermark: u64,
    pending: VecDeque<JournalRecord>,
    progress: tokio::sync::watch::Receiver<u64>,
    retirement: tokio::sync::watch::Receiver<bool>,
    heartbeat: tokio::time::Interval,
    heartbeat_interval: Duration,
    termination: Option<Termination>,
    connected: bool,
    needs_read: bool,
    checkpoint: bool,
    replay_complete: bool,
    finished: bool,
}

fn open_stream(
    bus: SseEventBusService,
    options: SseStreamOptions,
    global: bool,
) -> impl Stream<Item = Result<SseEvent, io::Error>> {
    let journal = bus.journal();
    let view = EventView {
        global,
        workspace: options.routing.workspace,
    };
    let progress = journal.subscribe(&view);
    let initial_watermark = journal.position();
    let position = options.after.unwrap_or(initial_watermark);
    let heartbeat_interval = options
        .heartbeat_interval
        .unwrap_or(Duration::from_millis(DEFAULT_HEARTBEAT_INTERVAL_MS))
        .max(Duration::from_millis(1));
    let observation = options.admission.or_else(|| bus.stream_registration().ok());
    let finished = observation.is_none() || !view.global && view.workspace.is_none();
    let state = SseStreamState {
        _observation: observation,
        retirement: bus.retirement(),
        bus,
        journal,
        view,
        position,
        scanned: position,
        initial_watermark,
        pending: VecDeque::new(),
        progress,
        heartbeat: interval_at(Instant::now() + heartbeat_interval, heartbeat_interval),
        heartbeat_interval,
        termination: options.termination,
        connected: false,
        needs_read: true,
        checkpoint: false,
        replay_complete: false,
        finished,
    };
    stream::unfold(state, |mut state| async move {
        state.next_frame().await.map(|frame| (frame, state))
    })
}

impl SseStreamState {
    async fn next_frame(&mut self) -> Option<Result<SseEvent, io::Error>> {
        loop {
            if self.finished || self.bus.is_retired() || *self.retirement.borrow() {
                return None;
            }
            if let Some(termination) = &mut self.termination
                && termination.as_mut().now_or_never().is_some()
            {
                return None;
            }
            let cursor = self.journal.cursor(&self.view, self.position);
            if !self.connected {
                self.connected = true;
                return Some(encoded(encode::connected(
                    &self.journal.identity(),
                    self.view.workspace.as_deref(),
                    self.view.global,
                    &cursor,
                )));
            }
            if let Some(record) = self.pending.pop_front() {
                self.position = record.event.sequence;
                return Some(encoded(encode::data_event(
                    &record,
                    &self.journal.cursor(&self.view, self.position),
                    self.view.global,
                )));
            }
            if self.checkpoint {
                self.checkpoint = false;
                self.position = self.scanned;
                self.replay_complete |= self.position >= self.initial_watermark;
                return Some(encoded(encode::checkpoint(
                    &self.journal.cursor(&self.view, self.position),
                    self.replay_complete,
                )));
            }
            if self.needs_read {
                self.needs_read = false;
                self.progress.borrow_and_update();
                let journal = self.journal.clone();
                let view = self.view.clone();
                let position = self.position;
                let page =
                    tokio::task::spawn_blocking(move || journal.read(&view, position, 64)).await;
                match page {
                    Ok(Ok(page)) => {
                        self.scanned = page.position;
                        self.checkpoint = !page.records.is_empty()
                            || page.position != self.position
                            || !self.replay_complete;
                        self.needs_read = page.position < page.high_watermark;
                        self.pending = page.records.into();
                        if self.checkpoint || !self.pending.is_empty() || self.needs_read {
                            continue;
                        }
                    }
                    result => {
                        self.finished = true;
                        let reason = match result {
                            Ok(Err(JournalError::HistoryExpired)) => "event_history_expired",
                            Ok(Err(JournalError::CursorMismatch)) => "event_cursor_mismatch",
                            _ => "event_journal_unavailable",
                        };
                        return Some(encoded(encode::stream_reset(reason, &cursor)));
                    }
                }
            }
            tokio::select! {
                biased;
                _ = wait_termination(&mut self.termination) => return None,
                _ = self.retirement.changed() => return None,
                changed = self.progress.changed() => {
                    if changed.is_err() { return None; }
                    self.needs_read = true;
                }
                _ = self.heartbeat.tick() => {
                    self.needs_read = true;
                    return Some(encoded(encode::heartbeat(self.heartbeat_interval.as_millis() as u64)));
                }
            }
        }
    }
}

fn encoded(result: encode::EncodeResult) -> Result<SseEvent, io::Error> {
    result.map_err(io::Error::other)
}

async fn wait_termination(termination: &mut Option<Termination>) {
    match termination {
        Some(signal) => signal.await,
        None => std::future::pending().await,
    }
}
