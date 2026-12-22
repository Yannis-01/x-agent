//! One writer owns all in-flight state. Concurrent agent runs can interleave.
mod business;
mod content;
mod facts;
use crate::queue::Output;
use crate::{
    diagnostics::Diagnostics,
    wire::{BodyField, OpenSpan, Span},
};
pub(crate) use facts::*;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

pub(crate) const MAX_RUNS: usize = 1024;
const MAX_OPERATIONS: usize = 128;
const IDLE: Duration = Duration::from_secs(30 * 60);
const APPROVAL_IDLE: Duration = Duration::from_secs(25 * 60 * 60);

struct Pending {
    span: OpenSpan,
    phase: Option<(Instant, PhaseStats)>,
    content: content::OperationBody,
}

impl Pending {
    fn finish(self, details: Details, outcome: Outcome, at: SystemTime) -> Span {
        let mut span = self.span.details(details);
        if let Some(input) = self.content.input {
            span.body(BodyField::ToolArguments, &input);
        }
        if let Some((_, stats)) = self.phase {
            span = span.phase(&stats);
        }
        span.finish(outcome, at)
    }
}

struct Active {
    root: OpenSpan,
    agent: Option<String>,
    started: Instant,
    last: Instant,
    children: HashMap<Operation, Pending>,
    stats: RunStats,
    capture: content::Capture,
}

impl Active {
    fn expired(&self, now: Instant) -> bool {
        let waiting = self
            .children
            .keys()
            .any(|op| matches!(op, Operation::Permission(_)));
        let limit = if waiting { APPROVAL_IDLE } else { IDLE };
        now.saturating_duration_since(self.last) >= limit
    }

    fn begin(
        &mut self,
        run: &Run,
        op: Operation,
        kind: Kind,
        time: (SystemTime, Instant),
        output: &Output,
        counts: &Diagnostics,
    ) -> bool {
        let (at, tick) = time;
        let Some(turn) = op.turn() else {
            return self.unmatched(counts);
        };
        if self.children.len() >= MAX_OPERATIONS {
            counts.state_limits.inc();
            self.stats.unmatched += 1;
            return false;
        }
        if self.children.contains_key(&op) {
            return self.unmatched(counts);
        }
        self.last = tick;
        // A phase surrounds zero or more reply attempts. A reply without a phase
        // is still useful when only the older notifications are available.
        let mut parent = &self.root;
        if matches!(op, Operation::Model { .. })
            && let Some(phase) = self
                .children
                .get_mut(&Operation::ModelPhase(turn.to_owned()))
            && let Some((start, stats)) = &mut phase.phase
        {
            if stats.replies == 0 {
                stats.first_reply_wait = tick.checked_duration_since(*start);
            }
            stats.replies += 1;
            parent = &phase.span;
        }
        let span = OpenSpan::start(Some(parent), run, kind, at).turn(turn);
        output.started(&span);
        let phase = matches!(op, Operation::ModelPhase(_)).then(|| (tick, PhaseStats::default()));
        if matches!(op, Operation::ModelPhase(_) | Operation::Model { .. }) {
            self.capture.turn(turn);
        }
        self.children.insert(
            op,
            Pending {
                span,
                phase,
                content: Default::default(),
            },
        );
        true
    }

    fn unmatched(&mut self, counts: &Diagnostics) -> bool {
        self.stats.unmatched += 1;
        counts.unmatched_events.inc();
        false
    }

    fn finish_without_start(
        &mut self,
        op: Operation,
        outcome: Outcome,
        counts: &Diagnostics,
    ) -> bool {
        match op {
            // The runtime can skip a phase before it ever emits Before.
            Operation::ModelPhase(_) if outcome == Outcome::Skipped => true,
            // Policy denials and cancellations can settle in preparation. Do not
            // invent an execution time or label all unpaired results as policy decisions.
            Operation::Tool { .. } => {
                let tools = &mut self.stats.unpaired_tools;
                match outcome {
                    Outcome::Completed => tools.completed += 1,
                    Outcome::Failed => tools.failed += 1,
                    Outcome::Rejected => tools.rejected += 1,
                    Outcome::Cancelled => tools.cancelled += 1,
                    Outcome::Skipped => tools.skipped += 1,
                    Outcome::Unknown => tools.unknown += 1,
                    _ => tools.other += 1,
                }
                counts.unpaired_tools.inc();
                true
            }
            _ => self.unmatched(counts),
        }
    }

    fn emit(&mut self, span: Span, output: &Output, counts: &Diagnostics) -> bool {
        if let Some(span) = output.record(span, &output.children, counts)
            && output.traces
            && output.children.try_send(span).is_err()
        {
            counts.dropped_children.inc();
            self.stats.dropped_children += 1;
            return false;
        }
        true
    }

    // No end means an unknown outcome, never a fabricated success or token total.
    fn settle(
        mut self,
        settlement: Option<(Outcome, Summary)>,
        output: &Output,
        counts: &Diagnostics,
        at: SystemTime,
    ) -> usize {
        let count = self.children.len();
        let slot = (output.traces && output.journal.is_none())
            .then(|| output.roots.try_reserve().ok())
            .flatten();
        self.stats.unfinished = count as u64;
        let mut lost = 0;
        for pending in self.children.into_values() {
            let span = pending.finish(Details::None, Outcome::Unknown, at);
            if let Some(span) = output.record(span, &output.children, counts)
                && output.traces
                && (slot.is_none() || output.children.try_send(span).is_err())
            {
                lost += 1;
            }
        }
        self.stats.dropped_children += lost as u64;
        counts.dropped_children.add(lost);
        let mut root = self.root.stats(&self.stats);
        let outcome = if let Some((outcome, summary)) = settlement {
            if summary.origin == "system" {
                self.capture.clear_prompt();
            }
            root = root.summary(&summary, outcome);
            outcome
        } else {
            Outcome::Unknown
        };
        self.capture
            .write(&mut root, outcome == Outcome::Completed && count == 0);
        let span = root.finish(outcome, at);
        let Some(span) = output.record(span, &output.roots, counts) else {
            return lost;
        };
        if !output.traces {
            return lost;
        }
        if let Some(slot) = slot {
            slot.send(span);
            lost
        } else {
            counts.dropped_roots.inc();
            1 + lost
        }
    }
}

#[derive(Default)]
pub(crate) struct Traces {
    runs: HashMap<Run, Active>,
    created: HashMap<String, Instant>,
    inputs: HashMap<String, (Instant, content::Waiting)>,
    counts: Arc<Diagnostics>,
}

fn unique<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

impl Traces {
    pub fn new(counts: Arc<Diagnostics>) -> Self {
        Self {
            counts,
            ..Default::default()
        }
    }

    pub fn close_one(&mut self, output: &Output, at: SystemTime) -> bool {
        let Some(key) = self.runs.keys().next().cloned() else {
            return false;
        };
        if let Some(active) = self.runs.remove(&key) {
            active.settle(None, output, &self.counts, at);
        }
        true
    }

    pub fn close(self, output: &Output, at: SystemTime) -> usize {
        self.runs
            .into_values()
            .map(|active| active.settle(None, output, &self.counts, at))
            .sum()
    }

    pub fn expire(&mut self, now: Instant, at: SystemTime, output: &Output) -> usize {
        self.created
            .retain(|_, tick| now.saturating_duration_since(*tick) < IDLE);
        self.inputs
            .retain(|_, (tick, _)| now.saturating_duration_since(*tick) < content::WINDOW);
        let mut n = 0;
        for (_, active) in self.runs.extract_if(|_, a| a.expired(now)) {
            active.settle(None, output, &self.counts, at);
            n += 1;
            if output.journal.as_ref().is_some_and(|b| b.borrow().full()) {
                break;
            }
        }
        self.counts.expired_runs.add(n);
        n
    }

    fn start(
        &mut self,
        run: Run,
        agent: Option<String>,
        parent: Option<String>,
        output: &Output,
        at: SystemTime,
        tick: Instant,
    ) -> bool {
        let created = self.created.remove(&run.session);
        if self.runs.contains_key(&run) {
            return true;
        }
        if self.runs.len() >= MAX_RUNS {
            self.counts.state_limits.inc();
            return false;
        }
        // Reusing an agent later must not link to an unrelated new run of its parent.
        // An already-started child keeps its own copy of the trace context after parent exit.
        let parent_span = parent.zip(created).and_then(|(id, birth)| {
            unique(self.runs.values().filter(|p| p.agent.as_ref() == Some(&id)))
                .filter(|p| p.started <= birth)
                .map(|p| &p.root)
        });
        let root = OpenSpan::start(parent_span, &run, Kind::Agent, at);
        output.started(&root);
        let waiting = self
            .inputs
            .remove(&run.session)
            .filter(|(t, _)| tick.saturating_duration_since(*t) < content::WINDOW)
            .map(|(_, w)| w);
        self.runs.insert(
            run,
            Active {
                root,
                agent,
                started: tick,
                last: tick,
                children: HashMap::new(),
                stats: RunStats::default(),
                capture: content::Capture::new(waiting),
            },
        );
        true
    }

    fn missing(&self) -> bool {
        self.counts.unmatched_events.inc();
        false
    }

    pub fn apply(&mut self, event: Event, output: &Output) -> bool {
        let Event { fact, at, tick } = event;
        let counts = &self.counts;
        match fact {
            Fact::Business(entry) => {
                output.business(self.business_log(*entry, at), counts);
                true
            }
            Fact::Content(data) => self.notice(*data, at, tick, output),
            Fact::Created(session) => {
                if self.created.len() >= MAX_RUNS && !self.created.contains_key(&session) {
                    counts.state_limits.inc();
                    return false;
                }
                self.created.insert(session, tick);
                true
            }
            Fact::Start { run, agent, parent } => self.start(run, agent, parent, output, at, tick),
            Fact::Turns(run, turns) => {
                let Some(active) = self.runs.get_mut(&run) else {
                    return self.missing();
                };
                active.stats.turns = Some(turns);
                active.last = tick;
                true
            }
            Fact::End(run, outcome, summary) => {
                let Some(active) = self.runs.remove(&run) else {
                    counts.unmatched_run_ends.inc();
                    if summary.failure().is_some() || outcome == Outcome::Failed {
                        counts.failed_run_ends_without_start.inc();
                    }
                    return false;
                };
                active.settle(Some((outcome, summary)), output, counts, at) == 0
            }
            Fact::Begin(run, op, kind) => {
                let Some(active) = self.runs.get_mut(&run) else {
                    return self.missing();
                };
                active.begin(&run, op, kind, (at, tick), output, counts)
            }
            Fact::Finish(run, op, outcome, details) => {
                let Some(active) = self.runs.get_mut(&run) else {
                    return self.missing();
                };
                if matches!(op, Operation::ModelPhase(_)) && outcome == Outcome::Skipped {
                    active.stats.skipped_phases += 1;
                }
                let Some(mut child) = active.children.remove(&op) else {
                    return active.finish_without_start(op, outcome, counts);
                };
                active.capture.reply(&op, &mut child, outcome);
                if outcome == Outcome::Abandoned
                    && let Operation::Model { turn, .. } = op
                    && let Some(parent) = active.children.get_mut(&Operation::ModelPhase(turn))
                    && let Some((_, phase)) = &mut parent.phase
                {
                    phase.abandoned += 1;
                }
                active.last = tick;
                active.emit(child.finish(details, outcome, at), output, counts)
            }
            Fact::Asked {
                session,
                call,
                request,
            } => {
                let Some((run, active)) =
                    unique(self.runs.iter_mut().filter(|(k, _)| k.session == session))
                else {
                    return self.missing();
                };
                let key = Operation::Permission(request);
                if active.children.len() >= MAX_OPERATIONS {
                    counts.state_limits.inc();
                    active.stats.unmatched += 1;
                    return false;
                }
                if active.children.contains_key(&key) {
                    return active.unmatched(counts);
                }
                let Some((turn, tool)) =
                    unique(active.children.iter().filter_map(|(op, child)| match op {
                        Operation::Tool { turn, call: id } if *id == call => {
                            Some((turn, &child.span))
                        }
                        _ => None,
                    }))
                else {
                    return active.unmatched(counts);
                };
                let span = OpenSpan::start(Some(tool), run, Kind::Permission, at).turn(turn);
                output.started(&span);
                active.children.insert(
                    key,
                    Pending {
                        span,
                        phase: None,
                        content: Default::default(),
                    },
                );
                active.last = tick;
                true
            }
            Fact::Resolved {
                session,
                request,
                outcome,
            } => {
                // Another run may have started while this request was pending.
                // Decide ownership before removing anything from either run.
                let key = Operation::Permission(request);
                if let Some((_, active)) = unique(self.runs.iter_mut().filter(|(run, active)| {
                    run.session == session && active.children.contains_key(&key)
                })) && let Some(child) = active.children.remove(&key)
                {
                    active.last = tick;
                    return active.emit(child.finish(Details::None, outcome, at), output, counts);
                }
                // Attribute an unmatched notification only when its run is unambiguous.
                if let Some((_, active)) = unique(
                    self.runs
                        .iter_mut()
                        .filter(|(run, _)| run.session == session),
                ) {
                    return active.unmatched(counts);
                }
                self.missing()
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/trace.rs"]
mod tests;
