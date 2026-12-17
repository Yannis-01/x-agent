//! The only adapter to upstream contracts. Discard free-form payloads, error details
//! and arbitrary envelope tags before enqueueing.
mod labels;

use crate::{
    diagnostics::Diagnostics,
    trace::{Details, Event, Fact, Kind, Operation, Outcome, Run},
};
use agent_runtime_contracts::{
    execution_and_scheduling::{Phase, PhaseResult},
    services::execution_and_scheduling::{LoopStage, LoopStageNotification, events as ev},
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ResourceError};
use permission_contracts::events::{
    PermissionRequestAsked, PermissionRequestOutcome, PermissionRequestResolved,
};
use std::{
    sync::Arc,
    time::{Instant, SystemTime},
};
use tokio::sync::mpsc;

enum Skip {
    Unrelated,
    Filtered,
}

type Projection = Result<Fact, Skip>;

// Message, tool call and permission request keys never leave the matcher. Some
// providers use printable delimiters such as '+' and '|' in otherwise valid IDs.
fn key(value: &str) -> Result<String, Skip> {
    if (1..=256).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(value.to_owned())
    } else {
        Err(Skip::Filtered)
    }
}

fn id(value: &str) -> Result<String, Skip> {
    if (1..=256).contains(&value.len())
        && !value.starts_with('/')
        && !value.contains("..")
        && !value.contains(":/")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:/".contains(&b))
    {
        Ok(value.to_owned())
    } else {
        Err(Skip::Filtered)
    }
}

fn optional_name(value: &str, stats: &Diagnostics) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    id(value).inspect_err(|_| stats.filtered()).ok()
}

fn run(session: &str, key: &str) -> Result<Run, Skip> {
    Ok(Run {
        session: id(session)?,
        id: id(key)?,
    })
}

fn stage(e: ev::EventEnvelope<LoopStageNotification>, stats: &Diagnostics) -> Projection {
    let p = e.properties;
    let run = || run(p.session_id.as_str(), p.run_id.as_str());
    let turn = || id(p.turn_id.as_ref().ok_or(Skip::Filtered)?.as_str());
    match p.stage {
        LoopStage::LoopStart => {
            let tag = |name: &str| optional_name(e.meta.tags.as_ref()?.get(name)?, stats);
            Ok(Fact::Start {
                run: run()?,
                agent: tag("agent_id"),
                parent: tag("parent_agent_id"),
            })
        }
        LoopStage::Before(Phase::ModelRequest) => Ok(Fact::Begin(
            run()?,
            Operation::ModelPhase(turn()?),
            Kind::ModelPhase,
        )),
        LoopStage::After {
            phase: Phase::ModelRequest,
            result,
            error,
            ..
        } => {
            let outcome = match result {
                PhaseResult::Completed => Outcome::Completed,
                PhaseResult::Failed => Outcome::Failed,
                PhaseResult::NotExecuted => Outcome::Skipped,
            };
            Ok(Fact::Finish(
                run()?,
                Operation::ModelPhase(turn()?),
                outcome,
                Details::ModelPhase {
                    error: error.map(labels::error),
                },
            ))
        }
        LoopStage::LoopEnd { turn_count, .. } => Ok(Fact::Turns(run()?, turn_count as u64)),
        _ => Err(Skip::Unrelated),
    }
}

struct Sink<'a> {
    ctx: &'a PluginRunContext,
    tx: mpsc::Sender<Event>,
    stats: Arc<Diagnostics>,
}

fn enqueue(tx: &mpsc::Sender<Event>, stats: &Diagnostics, projection: Projection) {
    let fact = match projection {
        Ok(fact) => fact,
        Err(Skip::Filtered) => return stats.filtered(),
        Err(Skip::Unrelated) => return,
    };
    let Ok(permit) = tx.try_reserve() else {
        return stats.input_full();
    };
    // Check after reservation so concurrent producers cannot consume the headroom
    // reserved for run boundaries. Dropping the permit releases the slot.
    if !matches!(&fact, Fact::Start { .. } | Fact::End(..))
        && tx.capacity() < tx.max_capacity() / 16
    {
        return stats.input_full();
    }
    permit.send(Event {
        fact,
        at: SystemTime::now(),
        tick: Instant::now(),
    });
}

impl Sink<'_> {
    fn listen<E: cordis_plugin_sdk::Event<Output = ()>>(
        &self,
        project: impl Fn(E::Args, &Diagnostics) -> Projection + Send + Sync + 'static,
    ) -> Result<(), ResourceError> {
        let tx = self.tx.clone();
        let stats = self.stats.clone();
        self.ctx.on(Listener::<E>::observer_sync(move |_, event| {
            enqueue(&tx, &stats, project(event, &stats));
            Ok(())
        })
        .options(ListenerOptions::global()))?;
        Ok(())
    }
}

pub(super) fn subscribe(
    ctx: &PluginRunContext,
    tx: mpsc::Sender<Event>,
    stats: Arc<Diagnostics>,
) -> Result<(), ResourceError> {
    let sink = Sink { ctx, tx, stats };
    sink.listen::<ev::AgentCreatedEvent>(|e, _| {
        Ok(Fact::Created(id(e
            .properties
            .identity
            .session_id
            .as_str())?))
    })?;
    sink.listen::<ev::LoopStageEvent>(stage)?;
    sink.listen::<ev::AgentCompletedEvent>(|e, _| {
        let p = e.properties;
        let run = run(p.identity.session_id.as_str(), p.run_id.as_str())?;
        let (outcome, summary) = labels::summary(&p);
        Ok(Fact::End(run, outcome, summary))
    })?;
    sink.listen::<ev::ContextAssemblyStartedEvent>(|e, _| {
        let p = e.properties;
        Ok(Fact::Begin(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Context(id(p.turn_id.as_str())?),
            Kind::Context,
        ))
    })?;
    sink.listen::<ev::ContextAssemblyCompletedEvent>(|e, _| {
        let p = e.properties;
        let (outcome, message_count, error) = match p.outcome {
            ev::ContextAssemblyOutcome::Completed { message_count } => {
                (Outcome::Completed, Some(message_count as u64), None)
            }
            ev::ContextAssemblyOutcome::Failed { reason, .. } => {
                (Outcome::Failed, None, Some(labels::error(reason)))
            }
        };
        Ok(Fact::Finish(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Context(id(p.turn_id.as_str())?),
            outcome,
            Details::Context {
                message_count,
                error,
            },
        ))
    })?;
    sink.listen::<ev::LlmReplyStartedEvent>(|e, stats| {
        let p = e.properties;
        Ok(Fact::Begin(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Model {
                turn: id(p.turn_id.as_str())?,
                message: key(&p.message_id)?,
            },
            Kind::Model {
                model: optional_name(&p.model_id, stats),
                provider: optional_name(&p.provider_id, stats),
            },
        ))
    })?;
    sink.listen::<ev::LlmReplyCompletedEvent>(|e, _| {
        let p = e.properties;
        let outcome = match p.outcome {
            ev::LlmReplyOutcome::Completed => Outcome::Completed,
            ev::LlmReplyOutcome::Failed { .. } => Outcome::Failed,
            ev::LlmReplyOutcome::Abandoned { .. } => Outcome::Abandoned,
        };
        Ok(Fact::Finish(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Model {
                turn: id(p.turn_id.as_str())?,
                message: key(&p.message_id)?,
            },
            outcome,
            Details::None,
        ))
    })?;
    sink.listen::<ev::ToolCallStartedEvent>(|e, stats| {
        let p = e.properties;
        Ok(Fact::Begin(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Tool {
                turn: id(p.turn_id.as_str())?,
                call: key(&p.call_id)?,
            },
            Kind::Tool {
                name: optional_name(&p.tool, stats),
            },
        ))
    })?;
    sink.listen::<ev::ToolCallCompletedEvent>(|e, _| {
        let p = e.properties;
        let (outcome, details) = labels::tool(&p.result);
        Ok(Fact::Finish(
            run(p.session_id.as_str(), p.run_id.as_str())?,
            Operation::Tool {
                turn: id(p.turn_id.as_str())?,
                call: key(&p.call_id)?,
            },
            outcome,
            details,
        ))
    })?;
    sink.listen::<PermissionRequestAsked>(|e, _| {
        Ok(Fact::Asked {
            session: id(e.session_id.as_deref().ok_or(Skip::Unrelated)?)?,
            call: key(e.properties.call_id.as_deref().ok_or(Skip::Unrelated)?)?,
            request: key(&e.properties.request_id)?,
        })
    })?;
    sink.listen::<PermissionRequestResolved>(|e, _| {
        Ok(Fact::Resolved {
            session: id(e.session_id.as_deref().ok_or(Skip::Unrelated)?)?,
            request: key(&e.properties.request_id)?,
            outcome: match e.properties.outcome {
                PermissionRequestOutcome::Approved => Outcome::Approved,
                PermissionRequestOutcome::Rejected => Outcome::Rejected,
                PermissionRequestOutcome::Expired => Outcome::Expired,
                PermissionRequestOutcome::Cancelled => Outcome::Cancelled,
            },
        })
    })
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/events.rs"]
mod tests;
