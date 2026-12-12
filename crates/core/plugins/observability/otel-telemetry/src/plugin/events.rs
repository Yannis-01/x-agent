//! The only module that knows the upstream event contracts. Discard all free-form
//! payloads, content, error details and arbitrary envelope tags before enqueueing.
use crate::trace::{Event, Fact, Kind, Operation, Outcome, Run, Usage};
use agent_runtime_contracts::{
    execution_and_scheduling::{LoopOutcome, ToolResult},
    services::execution_and_scheduling::{events as ev, loop_events::LoopStage},
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ResourceError};
use permission_contracts::events::{
    PermissionRequestAsked, PermissionRequestOutcome, PermissionRequestResolved,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Instant, SystemTime},
};
use tokio::sync::mpsc;

// Bound every dynamic field, including IDs used only as internal correlation keys.
fn id(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 256
        && !value.starts_with('/')
        && !value.contains("..")
        && !value.contains("://")
        && !value.contains(":/")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:/".contains(&b)))
    .then(|| value.to_owned())
}

fn run(session: &str, key: &str) -> Option<Run> {
    Some(Run {
        session: id(session)?,
        id: id(key)?,
    })
}

struct Sink<'a> {
    ctx: &'a PluginRunContext,
    tx: mpsc::Sender<Event>,
    dropped: Arc<AtomicUsize>,
}

impl Sink<'_> {
    fn listen<E: cordis_plugin_sdk::Event<Output = ()>>(
        &self,
        project: impl Fn(E::Args) -> Option<Fact> + Send + Sync + 'static,
    ) -> Result<(), ResourceError> {
        let tx = self.tx.clone();
        let dropped = self.dropped.clone();
        self.ctx.on(Listener::<E>::observer_sync(move |_, event| {
            if let Some(fact) = project(event) {
                let event = Event {
                    fact,
                    at: SystemTime::now(),
                    tick: Instant::now(),
                };
                if tx.try_send(event).is_err() {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(())
        })
        .options(ListenerOptions::global()))?;
        Ok(())
    }
}

pub(super) fn subscribe(
    ctx: &PluginRunContext,
    tx: mpsc::Sender<Event>,
    dropped: Arc<AtomicUsize>,
) -> Result<(), ResourceError> {
    let sink = Sink { ctx, tx, dropped };
    sink.listen::<ev::AgentCreatedEvent>(|e| {
        Some(Fact::Created(id(e
            .properties
            .identity
            .session_id
            .as_str())?))
    })?;
    sink.listen::<ev::LoopStageEvent>(|e| {
        let p = e.properties;
        if !matches!(p.stage, LoopStage::LoopStart) {
            return None;
        }
        let tag = |key: &str| id(e.meta.tags.as_ref()?.get(key)?);
        Some(Fact::Start {
            run: run(p.session_id.as_str(), p.run_id.as_str())?,
            agent: tag("agent_id"),
            parent: tag("parent_agent_id"),
        })
    })?;
    sink.listen::<ev::AgentCompletedEvent>(|e| {
        let p = e.properties;
        let outcome = match p.outcome {
            _ if p.abort_requested => Outcome::Cancelled,
            LoopOutcome::Completed => Outcome::Completed,
            LoopOutcome::Failed => Outcome::Failed,
            LoopOutcome::Stopped => Outcome::Stopped,
            LoopOutcome::Interrupted => Outcome::Cancelled,
        };
        Some(Fact::End(
            run(p.identity.session_id.as_str(), p.run_id.as_str())?,
            outcome,
            Usage {
                prompt: p.usage.prompt_tokens,
                completion: p.usage.completion_tokens,
                models: p.usage.model_requests,
                tools: p.usage.tool_calls,
            },
        ))
    })?;
    sink.listen::<ev::ContextAssemblyStartedEvent>(|e| {
        let p = e.properties;
        Some(Fact::Begin(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Context(id(p.turn_id.as_str())?),
            Kind::Context,
        ))
    })?;
    sink.listen::<ev::ContextAssemblyCompletedEvent>(|e| {
        let p = e.properties;
        let outcome = match p.outcome {
            ev::ContextAssemblyOutcome::Completed { .. } => Outcome::Completed,
            ev::ContextAssemblyOutcome::Failed { .. } => Outcome::Failed,
        };
        Some(Fact::Finish(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Context(id(p.turn_id.as_str())?),
            outcome,
        ))
    })?;
    sink.listen::<ev::LlmReplyStartedEvent>(|e| {
        let p = e.properties;
        Some(Fact::Begin(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Model {
                turn: id(p.turn_id.as_str())?,
                message: id(&p.message_id)?,
            },
            Kind::Model {
                model: id(&p.model_id),
                provider: id(&p.provider_id),
            },
        ))
    })?;
    sink.listen::<ev::LlmReplyCompletedEvent>(|e| {
        let p = e.properties;
        let outcome = match p.outcome {
            ev::LlmReplyOutcome::Completed => Outcome::Completed,
            ev::LlmReplyOutcome::Failed { .. } => Outcome::Failed,
            ev::LlmReplyOutcome::Abandoned { .. } => Outcome::Abandoned,
        };
        Some(Fact::Finish(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Model {
                turn: id(p.turn_id.as_str())?,
                message: id(&p.message_id)?,
            },
            outcome,
        ))
    })?;
    sink.listen::<ev::ToolCallStartedEvent>(|e| {
        let p = e.properties;
        Some(Fact::Begin(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Tool {
                turn: id(p.turn_id.as_str())?,
                call: id(&p.call_id)?,
            },
            Kind::Tool { name: id(&p.tool) },
        ))
    })?;
    sink.listen::<ev::ToolCallCompletedEvent>(|e| {
        let p = e.properties;
        let outcome = match p.result {
            ToolResult::Completed(data) if !data.is_error => Outcome::Completed,
            ToolResult::Completed(_) | ToolResult::Failed { .. } => Outcome::Failed,
            ToolResult::Rejected { .. } => Outcome::Rejected,
            ToolResult::Cancelled => Outcome::Cancelled,
            ToolResult::Skipped => Outcome::Skipped,
            ToolResult::OutcomeUnknown => Outcome::Unknown,
        };
        Some(Fact::Finish(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Tool {
                turn: id(p.turn_id.as_str())?,
                call: id(&p.call_id)?,
            },
            outcome,
        ))
    })?;
    sink.listen::<PermissionRequestAsked>(|e| {
        Some(Fact::Asked {
            session: id(e.session_id.as_deref()?)?,
            call: id(e.properties.call_id.as_deref()?)?,
            request: id(&e.properties.request_id)?,
        })
    })?;
    sink.listen::<PermissionRequestResolved>(|e| {
        Some(Fact::Resolved {
            session: id(e.session_id.as_deref()?)?,
            request: id(&e.properties.request_id)?,
            outcome: match e.properties.outcome {
                PermissionRequestOutcome::Approved => Outcome::Approved,
                PermissionRequestOutcome::Rejected => Outcome::Rejected,
                PermissionRequestOutcome::Expired => Outcome::Expired,
                PermissionRequestOutcome::Cancelled => Outcome::Cancelled,
            },
        })
    })
}
