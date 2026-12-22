//! Small, privacy-filtered facts used only inside this plugin.
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Run {
    pub session: String,
    pub id: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum Operation {
    Context(String),
    ModelPhase(String),
    Model { turn: String, message: String },
    Tool { turn: String, call: String },
    Permission(String),
}

impl Operation {
    pub(super) fn turn(&self) -> Option<&str> {
        match self {
            Self::Context(turn)
            | Self::ModelPhase(turn)
            | Self::Model { turn, .. }
            | Self::Tool { turn, .. } => Some(turn),
            Self::Permission(_) => None,
        }
    }
}

pub(crate) enum Kind {
    Agent,
    Context,
    ModelPhase,
    Model {
        model: Option<String>,
        provider: Option<String>,
    },
    Tool {
        name: Option<String>,
    },
    Permission,
}

#[derive(Copy, Clone, PartialEq, Eq)]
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

pub(crate) enum Details {
    None,
    Context {
        message_count: Option<u64>,
        error: Option<&'static str>,
    },
    ModelPhase {
        error: Option<&'static str>,
    },
    Tool {
        failure: Option<&'static str>,
        truncated: Option<bool>,
    },
}

#[derive(Default)]
pub(crate) struct Usage {
    pub prompt: u64,
    pub completion: u64,
    pub models: u32,
    pub tools: u32,
}

pub(crate) struct FailureInfo {
    pub phase: &'static str,
    pub reason: &'static str,
    pub retryable: bool,
}

#[derive(Default)]
pub(crate) struct Summary {
    pub usage: Usage,
    pub origin: &'static str,
    pub loop_outcome: &'static str,
    pub abort_requested: bool,
    pub instance_faulted: bool,
    pub stop_reason: Option<&'static str>,
    pub error_count: u64,
    pub first_error: Option<FailureInfo>,
}

impl Summary {
    // A late abort changes the reported outcome, but cannot undo a loop failure.
    pub(crate) fn failure(&self) -> Option<&'static str> {
        if self.instance_faulted {
            Some("instance_faulted")
        } else {
            (self.loop_outcome == "failed").then_some("failed")
        }
    }
}

#[derive(Default)]
pub(crate) struct UnpairedTools {
    pub completed: u64,
    pub failed: u64,
    pub rejected: u64,
    pub cancelled: u64,
    pub skipped: u64,
    pub unknown: u64,
    pub other: u64,
}

#[derive(Default)]
pub(crate) struct RunStats {
    pub turns: Option<u64>,
    pub unmatched: u64,
    pub dropped_children: u64,
    pub unfinished: u64,
    pub unpaired_tools: UnpairedTools,
    pub skipped_phases: u64,
}

#[derive(Default)]
pub(crate) struct PhaseStats {
    pub first_reply_wait: Option<Duration>,
    pub replies: u64,
    pub abandoned: u64,
}

pub(crate) enum Fact {
    Business(Box<agent_telemetry::Diagnostic>),
    Content(Box<crate::content::Notice>),
    Created(String),
    Start {
        run: Run,
        agent: Option<String>,
        parent: Option<String>,
    },
    Turns(Run, u64),
    End(Run, Outcome, Summary),
    Begin(Run, Operation, Kind),
    Finish(Run, Operation, Outcome, Details),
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
