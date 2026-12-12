//! One writer owns all in-flight state. Facts contain only bounded identifiers and enums.
//! No SDK/global context or current-thread parent: concurrent agent runs can interleave.
use crate::wire::{OpenSpan, Span};
use std::{
    collections::HashMap,
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::mpsc;

const MAX_RUNS: usize = 1024;
const MAX_OPERATIONS: usize = 128;
const IDLE: Duration = Duration::from_secs(30 * 60);
// Allow a full day for a user decision, plus a bounded margin for settlement.
const APPROVAL_IDLE: Duration = Duration::from_secs(25 * 60 * 60);

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Run {
    pub session: String,
    pub id: String,
}

#[derive(PartialEq, Eq, Hash)]
pub(crate) enum Operation {
    Context(String),
    Model { turn: String, message: String },
    Tool { turn: String, call: String },
    Permission(String),
}

impl Operation {
    fn turn(&self) -> Option<&str> {
        match self {
            Self::Context(turn) | Self::Model { turn, .. } | Self::Tool { turn, .. } => Some(turn),
            Self::Permission(_) => None,
        }
    }
}

pub(crate) enum Kind {
    Agent,
    Context,
    Model {
        model: Option<String>,
        provider: Option<String>,
    },
    Tool {
        name: Option<String>,
    },
    Permission,
}

pub(crate) enum Outcome {
    Completed,
    Failed,
    Approved,
    Rejected,
    Expired,
    Abandoned,
    Cancelled,
    Stopped,
    Skipped,
    Unknown,
}

#[derive(Default)]
pub(crate) struct Usage {
    pub prompt: u64,
    pub completion: u64,
    pub models: u32,
    pub tools: u32,
}

pub(crate) enum Fact {
    Created(String),
    Start {
        run: Run,
        agent: Option<String>,
        parent: Option<String>,
    },
    End(Run, Outcome, Usage),
    Begin(Run, Operation, Kind),
    Finish(Run, Operation, Outcome),
    Asked {
        session: String,
        call: String,
        request: String,
    },
    Resolved {
        session: String,
        request: String,
        outcome: Outcome,
    },
}

pub(crate) struct Event {
    pub fact: Fact,
    pub at: SystemTime,
    pub tick: Instant,
}

struct Active {
    root: OpenSpan,
    agent: Option<String>,
    started: Instant,
    last: Instant,
    children: HashMap<Operation, OpenSpan>,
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

    // A missing settlement conveys neither success nor token totals. Queue the root first.
    fn seal(self, output: &mpsc::Sender<Span>, at: SystemTime) -> usize {
        let mut lost = 0;
        for span in std::iter::once(self.root).chain(self.children.into_values()) {
            if output.try_send(span.finish(Outcome::Unknown, at)).is_err() {
                lost += 1;
            }
        }
        lost
    }
}

#[derive(Default)]
pub(crate) struct Traces {
    runs: HashMap<Run, Active>,
    created: HashMap<String, Instant>,
}

fn unique<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

impl Traces {
    /// Seal interrupted traces on graceful retirement and count spans lost to backpressure.
    pub fn close(self, output: &mpsc::Sender<Span>, at: SystemTime) -> usize {
        self.runs
            .into_values()
            .map(|active| active.seal(output, at))
            .sum()
    }

    // Approval events carry a session but no RunId. Never guess across simultaneous runs.
    fn for_session(&mut self, session: &str) -> Option<(&Run, &mut Active)> {
        unique(self.runs.iter_mut().filter(|(k, _)| k.session == session))
    }

    /// Count expired runs regardless of whether their unfinished spans fit in the queue.
    pub fn expire(&mut self, now: Instant, at: SystemTime, output: &mpsc::Sender<Span>) -> usize {
        self.created
            .retain(|_, tick| now.saturating_duration_since(*tick) < IDLE);
        let mut expired = 0;
        for (_, active) in self.runs.extract_if(|_, active| active.expired(now)) {
            active.seal(output, at);
            expired += 1;
        }
        expired
    }

    fn start(
        &mut self,
        run: Run,
        agent: Option<String>,
        parent: Option<String>,
        at: SystemTime,
        tick: Instant,
    ) -> bool {
        let created = self.created.remove(&run.session);
        if self.runs.contains_key(&run) {
            return true;
        }
        if self.runs.len() >= MAX_RUNS {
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
        self.runs.insert(
            run,
            Active {
                root,
                agent,
                started: tick,
                last: tick,
                children: HashMap::new(),
            },
        );
        true
    }

    /// False means a fact could not be associated safely or a capacity limit was reached.
    pub fn apply(&mut self, event: Event, output: &mpsc::Sender<Span>) -> bool {
        let Event { fact, at, tick } = event;
        let finished = match fact {
            Fact::Created(session) => {
                if self.created.len() >= MAX_RUNS {
                    return false;
                }
                self.created.insert(session, tick);
                return true;
            }
            Fact::Start { run, agent, parent } => return self.start(run, agent, parent, at, tick),
            Fact::End(run, outcome, usage) => {
                let Some(active) = self.runs.remove(&run) else {
                    return false;
                };
                // Reserve the next queue slot for the agent summary, even if children are incomplete.
                let mut accepted = output
                    .try_send(active.root.usage(usage).finish(outcome, at))
                    .is_ok();
                for span in active.children.into_values() {
                    accepted &= output.try_send(span.finish(Outcome::Unknown, at)).is_ok();
                }
                return accepted;
            }
            Fact::Begin(run, op, kind) => {
                let Some(active) = self.runs.get_mut(&run) else {
                    return false;
                };
                let Some(turn) = op.turn() else {
                    return false;
                };
                if active.children.len() >= MAX_OPERATIONS || active.children.contains_key(&op) {
                    return false;
                }
                active.last = tick;
                let span = OpenSpan::start(Some(&active.root), &run, kind, at).turn(turn);
                active.children.insert(op, span);
                return true;
            }
            Fact::Finish(run, op, outcome) => {
                let Some(active) = self.runs.get_mut(&run) else {
                    return false;
                };
                let Some(span) = active.children.remove(&op) else {
                    return false;
                };
                active.last = tick;
                span.finish(outcome, at)
            }
            Fact::Asked {
                session,
                call,
                request,
            } => {
                let Some((run, active)) = self.for_session(&session) else {
                    return false;
                };
                let key = Operation::Permission(request);
                if active.children.len() >= MAX_OPERATIONS || active.children.contains_key(&key) {
                    return false;
                }
                let Some((turn, tool)) =
                    unique(active.children.iter().filter_map(|(op, span)| match op {
                        Operation::Tool { turn, call: id } if *id == call => Some((turn, span)),
                        _ => None,
                    }))
                else {
                    return false;
                };
                let span = OpenSpan::start(Some(tool), run, Kind::Permission, at).turn(turn);
                active.children.insert(key, span);
                active.last = tick;
                return true;
            }
            Fact::Resolved {
                session,
                request,
                outcome,
            } => {
                let Some((_, active)) = self.for_session(&session) else {
                    return false;
                };
                let Some(span) = active.children.remove(&Operation::Permission(request)) else {
                    return false;
                };
                active.last = tick;
                span.finish(outcome, at)
            }
        };
        output.try_send(finished).is_ok()
    }
}

#[cfg(test)]
#[path = "../tests/unit/trace.rs"]
mod tests;
