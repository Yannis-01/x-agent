//! Read-only Cordis notifications. Keep payloads out of diagnostics and logs.
use super::*;
use crate::content::{Body, Notice};
use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use context_management_contracts::session::{Message, MessageBlock, service::MessageCreatedEvent};
use tool_execution_contracts::{ToolOutcome, ToolResultEvent, ToolRunningEvent};

fn notice(data: Notice) -> Projection {
    Ok(Fact::Content(Box::new(data)))
}

fn result_body(content: &str, structured: Option<&serde_json::Value>) -> Body {
    if content.is_empty()
        && let Some(object) = structured
    {
        return Body::json(object);
    }
    Body::raw(content)
}

pub(super) fn tool_input(capture: bool, value: &serde_json::Value) -> Body {
    if capture {
        Body::json(value)
    } else {
        Body::default()
    }
}

fn messages(sink: &Sink<'_>) -> Result<(), ResourceError> {
    sink.listen::<ev::AgentLoopStartEvent>(|e, _| {
        let p = e.properties;
        notice(Notice::Submission {
            session: id(p.session_id.as_str())?,
            id: key(p.submission_id.as_str())?,
        })
    })?;
    sink.listen::<MessageCreatedEvent>(|e, _| {
        let session = id(e.session_id.as_deref().ok_or(Skip::Unrelated)?)?;
        let p = e.properties;
        let Message::User(user) = p.message else {
            return Err(Skip::Unrelated);
        };
        if user.head.is_mute || user.synthesized {
            return Err(Skip::Unrelated);
        }
        let mut text = String::new();
        for part in user.content {
            if let MessageBlock::Text { text: value } = part {
                let n = value.len().min(crate::content::LIMIT + 4 - text.len());
                text.push_str(&value[..value.floor_char_boundary(n)]);
                if text.len() > crate::content::LIMIT {
                    break;
                }
            }
        }
        if text.is_empty() {
            return Err(Skip::Unrelated);
        }
        notice(Notice::User {
            session,
            id: key(&p.message_id.0)?,
            text: Body::raw(&text),
            prompt: user
                .head
                .meta
                .get("isUserPrompt")
                .and_then(serde_json::Value::as_bool)
                == Some(true),
        })
    })?;
    sink.listen::<ev::LlmBlockReceivedEvent>(|e, _| {
        let p = e.properties;
        let ev::LlmBlockContent::Text { text } = p.block.content else {
            return Err(Skip::Unrelated);
        };
        if p.block.ended_at_ms.is_none() {
            return Err(Skip::Unrelated);
        }
        let index = p
            .block
            .part_id
            .strip_prefix("prt_")
            .and_then(|v| v.parse().ok())
            .ok_or(Skip::Filtered)?;
        notice(Notice::Block {
            run: run(p.session_id.as_str(), p.run_id.as_str())?,
            op: Operation::Model {
                turn: id(p.turn_id.as_str())?,
                message: key(&p.block.message_id)?,
            },
            index,
            text: Body::raw(&text),
        })
    })?;
    Ok(())
}

pub(super) fn subscribe(sink: &Sink<'_>, capture: bool) -> Result<(), ResourceError> {
    if capture {
        messages(sink)?;
    }
    sink.listen::<ev::ToolCallCompletedEvent>(move |e, _| {
        let p = e.properties;
        let (outcome, details) = labels::tool(&p.result);
        let output = match &p.result {
            ToolResult::Completed(data) if capture => {
                Some(result_body(&data.content, data.structured.as_ref()))
            }
            _ => None,
        };
        notice(Notice::Tool {
            run: run(p.session_id.as_str(), p.run_id.as_str())?,
            op: Operation::Tool {
                turn: id(p.turn_id.as_str())?,
                call: key(&p.call_id)?,
            },
            outcome,
            details,
            input: tool_input(capture, &p.input),
            output,
        })
    })?;
    // AgentKernel may only publish execution-layer notifications. A matching
    // upper-layer call always wins, so the same operation is never counted twice.
    sink.listen::<ToolRunningEvent>(move |p, stats| {
        notice(Notice::Running {
            invocation: p.invocation,
            input: tool_input(capture, &p.effective_arguments),
            session: id(p.caller.session_id().as_str())?,
            call: key(p.call.call_id.as_str())?,
            name: optional_name(p.call.name.as_str(), stats),
        })
    })?;
    sink.listen::<ToolResultEvent>(move |p, _| {
        let r = p.result;
        let input = r.effective_arguments().unwrap_or(&r.call().arguments);
        let (outcome, output, truncated) = match r.outcome() {
            Ok(ToolOutcome::Completed(d)) => (
                if d.is_error {
                    Outcome::Failed
                } else {
                    Outcome::Completed
                },
                capture.then(|| result_body(&d.content, d.structured.as_ref())),
                Some(d.truncated),
            ),
            Ok(ToolOutcome::Denied { .. }) => (Outcome::Rejected, None, None),
            Ok(ToolOutcome::Deferred { .. }) => (Outcome::Skipped, None, None),
            Err(_) => (Outcome::Failed, None, None),
        };
        notice(Notice::Returned {
            invocation: p.invocation,
            session: id(r.caller().session_id().as_str())?,
            call: key(r.call().call_id.as_str())?,
            outcome,
            details: Details::Tool {
                failure: None,
                truncated,
            },
            input: tool_input(capture, input),
            output,
        })
    })
}
