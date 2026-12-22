//! Correlate read-only notifications on the single trace worker. Never retrieve history.
use super::*;
use crate::content::{Blocks, Body, Notice};
use tool_execution_contracts::ToolInvocationReference;

pub(super) const WINDOW: Duration = Duration::from_secs(10);

pub(super) enum Waiting {
    Submission(String),
    Confirmed(String, Body),
    Ambiguous,
}

#[derive(Default)]
pub(super) struct Capture {
    submission: Option<String>,
    input: Option<(Body, &'static str)>,
    turn: Option<String>,
    answer: Option<Body>,
    successes: usize,
}

impl Capture {
    pub(super) fn new(waiting: Option<Waiting>) -> Self {
        let mut capture = Self::default();
        match waiting {
            Some(Waiting::Submission(id)) => capture.submission = Some(id),
            Some(Waiting::Confirmed(_, text)) => {
                capture.input = Some((text, "confirmed_prompt_inferred"))
            }
            _ => {}
        }
        capture
    }

    pub(super) fn clear_prompt(&mut self) {
        self.input = None;
    }

    pub(super) fn turn(&mut self, turn: &str) {
        if self.turn.as_deref() != Some(turn) {
            self.turn = Some(turn.to_owned());
            self.answer = None;
            self.successes = 0;
        }
    }

    pub(super) fn reply(&mut self, op: &Operation, child: &mut Pending, outcome: Outcome) {
        let Operation::Model { turn, .. } = op else {
            return;
        };
        let mut body = std::mem::take(&mut child.content.blocks).finish();
        if let Some(text) = &body
            && !child.span.body(BodyField::AssistantMessage, text)
        {
            body = None;
        }
        if outcome == Outcome::Completed && self.turn.as_ref() == Some(turn) {
            self.successes += 1;
            self.answer = body;
        } else if self.turn.as_ref() == Some(turn) {
            self.answer = None;
        }
    }

    pub(super) fn write(self, root: &mut OpenSpan, complete: bool) {
        if let Some((text, source)) = self.input {
            root.body(BodyField::UserMessage, &text);
            root.source("codeagent.input.source", source);
        }
        if complete
            && self.successes == 1
            && let Some(text) = self.answer
        {
            root.body(BodyField::AssistantMessage, &text);
            root.source("codeagent.output.source", "last_turn_reconstructed");
        }
    }
}

#[derive(Default)]
pub(super) struct OperationBody {
    blocks: Blocks,
    invocation: Option<ToolInvocationReference>,
    pub(super) input: Option<Body>,
}

impl Traces {
    fn remember(&mut self, session: String, tick: Instant, item: Waiting) {
        if self.inputs.len() >= MAX_RUNS && !self.inputs.contains_key(&session) {
            self.counts.state_limits.inc();
            return;
        }
        let Some(entry) = self.inputs.get_mut(&session) else {
            self.inputs.insert(session, (tick, item));
            return;
        };
        if tick.saturating_duration_since(entry.0) < WINDOW {
            let old = &entry.1;
            match (old, &item) {
                (Waiting::Submission(a), Waiting::Submission(b))
                | (Waiting::Confirmed(a, _), Waiting::Confirmed(b, _))
                    if a == b =>
                {
                    return;
                }
                _ => {
                    *entry = (tick, Waiting::Ambiguous);
                    return;
                }
            }
        }
        *entry = (tick, item);
    }

    pub(super) fn notice(
        &mut self,
        data: Notice,
        at: SystemTime,
        tick: Instant,
        output: &Output,
    ) -> bool {
        let (run, op, outcome, details, input, body) = match data {
            Notice::Submission { session, id } => {
                self.remember(session, tick, Waiting::Submission(id));
                return true;
            }
            Notice::User {
                session,
                id,
                text,
                prompt,
            } => {
                if let Some(active) = unique(self.runs.iter_mut().filter_map(|(run, a)| {
                    (run.session == session && a.capture.submission.as_ref() == Some(&id))
                        .then_some(a)
                })) {
                    active.capture.input = Some((text, "submission_id"));
                } else if prompt && !self.runs.keys().any(|r| r.session == session) {
                    self.remember(session, tick, Waiting::Confirmed(id, text));
                }
                return true;
            }
            Notice::Turn(run, turn) => {
                if let Some(active) = self.runs.get_mut(&run) {
                    active.capture.turn(&turn);
                }
                return true;
            }
            Notice::Block {
                run,
                op,
                index,
                text,
            } => {
                let Some(child) = self
                    .runs
                    .get_mut(&run)
                    .and_then(|a| a.children.get_mut(&op))
                else {
                    return self.missing();
                };
                child.content.blocks.insert(index, text);
                return true;
            }
            Notice::StartTool {
                run,
                op,
                name,
                input,
            } => {
                let Some(active) = self.runs.get_mut(&run) else {
                    return self.missing();
                };
                if !active.begin(
                    &run,
                    op.clone(),
                    Kind::Tool { name },
                    (at, tick),
                    output,
                    &self.counts,
                ) {
                    return false;
                }
                if let Some(child) = active.children.get_mut(&op) {
                    child.content.input = Some(input);
                }
                return true;
            }
            Notice::Running {
                session,
                call,
                name,
                invocation,
                input,
            } => {
                let Some((run, active)) =
                    unique(self.runs.iter_mut().filter(|(r, _)| r.session == session))
                else {
                    return true;
                };
                if active.capture.submission.is_some() {
                    return true;
                }
                let Some(turn) = active.capture.turn.clone() else {
                    return true;
                };
                let op = Operation::Tool { turn, call };
                if active.children.contains_key(&op) {
                    return true;
                }
                if !active.begin(
                    run,
                    op.clone(),
                    Kind::Tool { name },
                    (at, tick),
                    output,
                    &self.counts,
                ) {
                    return false;
                }
                if let Some(child) = active.children.get_mut(&op) {
                    child.content.invocation = Some(invocation);
                    child.content.input = Some(input);
                    child
                        .span
                        .source("codeagent.tool.source", "execution_session_inferred");
                }
                return true;
            }
            Notice::Returned {
                session,
                call,
                outcome,
                details,
                input,
                output,
                invocation,
            } => {
                let Some((run, op)) = unique(
                    self.runs
                        .iter()
                        .filter(|(r, _)| r.session == session)
                        .flat_map(|(r, a)| a.children.iter().map(move |(op, c)| (r, op, c)))
                        .filter_map(|(r, op, c)| {
                            (matches!(op,Operation::Tool{call:id,..} if *id==call)
                                && c.content.invocation.as_ref() == Some(&invocation))
                            .then_some((r, op))
                        }),
                ) else {
                    return true;
                };
                (run.clone(), op.clone(), outcome, details, input, output)
            }
            Notice::Tool {
                run,
                op,
                outcome,
                details,
                input,
                output,
            } => (run, op, outcome, details, input, output),
        };
        if let Some(child) = self
            .runs
            .get_mut(&run)
            .and_then(|a| a.children.get_mut(&op))
        {
            child.content.input = Some(input);
            if let Some(body) = body {
                child.span.body(BodyField::ToolResult, &body);
            }
        }
        self.apply(
            Event {
                fact: Fact::Finish(run, op, outcome, details),
                at,
                tick,
            },
            output,
        )
    }
}
