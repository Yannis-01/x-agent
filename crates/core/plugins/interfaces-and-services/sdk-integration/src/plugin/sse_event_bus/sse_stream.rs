use super::{SseEventBusService, encode, observation::Subscription, routing::EventRouting};
use agent_event_journal::{EventJournal, EventView, JournalError, JournalRecord};
use axum::response::sse::{Event as SseEvent, Sse};
use futures_util::{Future, FutureExt, Stream, stream};
use sdk_integration_contracts::services::sse_output::{SseOutputError, SseOutputFrame};
use std::panic::{AssertUnwindSafe, catch_unwind};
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
    pub cursor_frames: Option<bool>,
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
    subscription: Subscription,
    _admission: Option<core_contracts::sse_event::EventRegistration>,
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
    cursor_frames: bool,
    journal_controls: bool,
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
        .unwrap_or_else(|| Duration::from_secs(bus.limits().heartbeat_seconds))
        .max(Duration::from_millis(1));
    let observation = options.admission.or_else(|| bus.stream_registration().ok());
    let finished = observation.is_none() || !view.global && view.workspace.is_none();
    let state = SseStreamState {
        subscription: Subscription::start(global),
        _admission: observation,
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
        cursor_frames: options.cursor_frames.unwrap_or(true),
        journal_controls: options.cursor_frames == Some(true),
    };
    if finished {
        state.subscription.context.complete("rejected");
    }
    stream::unfold(state, |mut state| async move {
        let connecting = !state.connected;
        let context = state.subscription.context.clone();
        let Some(frame) = agent_observation::in_turn(Some(context), state.next_frame()).await
        else {
            state.subscription.context.complete("completed");
            return None;
        };
        if frame.is_err() {
            state.subscription.failed("sse_output");
            state.finished = true;
        } else if state.finished {
            state.subscription.failed("stream_reset");
        } else if connecting {
            state.subscription.context.log("sse.connected");
        }
        Some((frame, state))
    })
}

impl SseStreamState {
    fn encode(&self, frame: SseOutputFrame, cursor: Option<&str>) -> Result<SseEvent, io::Error> {
        self.encode_with_parent(frame, cursor, None)
    }

    fn encode_with_parent(
        &self,
        frame: SseOutputFrame,
        cursor: Option<&str>,
        parent: Option<&str>,
    ) -> Result<SseEvent, io::Error> {
        catch_unwind(AssertUnwindSafe(|| {
            let wire = if self.journal_controls && !matches!(&frame, SseOutputFrame::Data { .. }) {
                // Cursor-aware control frames are journal metadata. Business
                // payloads must always pass through the SDK projection.
                encode::standard(&frame)
            } else {
                self.bus.convert_output(&frame).map_err(io::Error::other)?
            };
            let max = self.bus.limits().max_frame_bytes;
            match parent {
                Some(parent) if self.subscription.negotiated => {
                    encode::traced_frame(wire, self.view.global, parent, cursor, max)
                }
                _ => encode::frame(&wire, cursor, max),
            }
        }))
        .unwrap_or_else(|_| Err(io::Error::other("SSE output adapter panicked")))
    }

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
                return Some(self.encode(
                    SseOutputFrame::Connected {
                        epoch: self.bus.epoch(),
                        journal_id: self.journal.identity(),
                        workspace: self.view.workspace.clone(),
                        global: self.view.global,
                        cursor,
                    },
                    None,
                ));
            }
            if let Some(record) = self.pending.pop_front() {
                let event = match record.public_event() {
                    Ok(event) => event,
                    Err(_) => {
                        self.finished = true;
                        return Some(Err(io::Error::other("invalid journal event envelope")));
                    }
                };
                let next_position = record.event.sequence;
                let next_cursor = self.journal.cursor(&self.view, next_position);
                let result = self.encode_with_parent(
                    SseOutputFrame::Data {
                        event,
                        fact_id: record.event.id,
                        parent_session_id: record.event.parent_session_id,
                        global: self.view.global,
                    },
                    self.cursor_frames.then_some(next_cursor.as_str()),
                    record.traceparent.as_deref(),
                );
                match result {
                    Ok(frame) => {
                        self.position = next_position;
                        return Some(Ok(frame));
                    }
                    Err(error)
                        if matches!(
                            error
                                .get_ref()
                                .and_then(|cause| cause.downcast_ref::<SseOutputError>()),
                            Some(SseOutputError::InvalidEnvelope)
                        ) =>
                    {
                        // Retrying this record cannot make its properties match the SDK contract.
                        self.position = next_position;
                        continue;
                    }
                    Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
                        self.bus.note_lag();
                        self.finished = true;
                        return Some(self.encode(
                            SseOutputFrame::Reset {
                                reason: "event_frame_too_large".into(),
                                cursor,
                                current_event_id: self.bus.current_event_id(),
                            },
                            None,
                        ));
                    }
                    Err(error) => return Some(Err(error)),
                }
            }
            if self.checkpoint {
                self.checkpoint = false;
                if !self.cursor_frames {
                    self.position = self.scanned;
                    self.replay_complete |= self.position >= self.initial_watermark;
                    continue;
                }
                let next_cursor = self.journal.cursor(&self.view, self.scanned);
                let replay_complete =
                    self.replay_complete || self.scanned >= self.initial_watermark;
                let result = self.encode(
                    SseOutputFrame::Checkpoint {
                        cursor: next_cursor.clone(),
                        replay_complete,
                    },
                    Some(&next_cursor),
                );
                if result.is_ok() {
                    self.position = self.scanned;
                    self.replay_complete = replay_complete;
                }
                return Some(result);
            }
            if self.needs_read {
                self.needs_read = false;
                self.progress.borrow_and_update();
                let journal = self.journal.clone();
                let view = self.view.clone();
                let position = self.position;
                // Pull only when the transport polls. One bounded page per connection,
                // with no independent per-subscriber producer or unbounded backlog.
                let limits = self.bus.limits();
                let page = tokio::task::spawn_blocking(move || {
                    journal.read_bounded(
                        &view,
                        position,
                        limits.pending_frames,
                        limits.page_bytes(),
                    )
                })
                .await;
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
                            Ok(Err(JournalError::Io(err)))
                                if err.kind() == io::ErrorKind::FileTooLarge =>
                            {
                                self.bus.note_lag();
                                "event_frame_too_large"
                            }
                            Ok(Err(JournalError::HistoryExpired)) => "event_history_expired",
                            Ok(Err(JournalError::CursorMismatch)) => "event_cursor_mismatch",
                            _ => "event_journal_unavailable",
                        };
                        return Some(self.encode(
                            SseOutputFrame::Reset {
                                reason: reason.into(),
                                cursor,
                                current_event_id: self.bus.current_event_id(),
                            },
                            None,
                        ));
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
                    return Some(self.encode(SseOutputFrame::Heartbeat {
                        interval_ms: self.heartbeat_interval.as_millis() as u64,
                    }, None));
                }
            }
        }
    }
}

async fn wait_termination(termination: &mut Option<Termination>) {
    match termination {
        Some(signal) => signal.await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/sse_stream.rs"]
mod tests;
