//! Correlate explicit, independent producer keys with the same state used to build
//! traces. Never infer an operation solely from the most recently seen session.
use super::{Active, Operation, Traces, unique};
use crate::wire::{Span, count, nanos, text};
use agent_telemetry::{Diagnostic, Keys, Level};
use opentelemetry_proto::tonic::{
    common::v1::{AnyValue, any_value::Value},
    logs::v1::LogRecord,
};
use std::time::SystemTime;

fn operation<'a>(active: &'a Active, keys: &Keys) -> Option<&'a Span> {
    let find = |predicate: &dyn Fn(&Operation) -> bool| {
        unique(active.children.iter().filter_map(|(op, pending)| {
            if keys
                .turn_id
                .as_deref()
                .zip(op.turn())
                .is_some_and(|(want, got)| want != got)
            {
                return None;
            }
            predicate(op).then(|| pending.span.as_span())
        }))
    };
    let tool = keys
        .call_id
        .as_ref()
        .and_then(|id| find(&|op| matches!(op, Operation::Tool { call, .. } if call == id)));
    if let Some(id) = &keys.approval_id
        && let Some(span) = find(&|op| matches!(op, Operation::Permission(v) if v == id))
    {
        // A conflicting tool or turn cannot be reconciled by a request ID alone.
        if keys.call_id.is_some() && !tool.is_some_and(|s| s.span_id == span.parent_span_id) {
            return None;
        }
        return Some(span);
    }
    if keys.call_id.is_some() {
        return tool;
    }
    if let Some(id) = &keys.message_id {
        return find(&|op| matches!(op, Operation::Model { message, .. } if message == id));
    }
    if keys.model {
        return find(&|op| matches!(op, Operation::Model { .. }))
            .or_else(|| find(&|op| matches!(op, Operation::ModelPhase(_))));
    }
    if keys.context {
        return find(&|op| matches!(op, Operation::Context(_)));
    }
    None
}

impl Traces {
    fn business_span<'a>(&'a self, keys: &Keys) -> Option<&'a Span> {
        let matched = |active: &'a Active| {
            operation(active, keys).or_else(|| keys.run_id.is_some().then(|| active.root.as_span()))
        };
        if let (Some(session), Some(id)) = (&keys.session_id, &keys.run_id) {
            let run = super::Run {
                session: session.clone(),
                id: id.clone(),
            };
            return self.runs.get(&run).and_then(matched);
        }
        if keys.run_id.is_none() && keys.session_id.is_none() {
            return None;
        }
        if keys.run_id.is_none()
            && keys.approval_id.is_none()
            && keys.call_id.is_none()
            && keys.message_id.is_none()
            && !(keys.turn_id.is_some() && (keys.model || keys.context))
        {
            return None;
        }
        unique(self.runs.iter().filter_map(|(run, active)| {
            if keys.session_id.as_ref().is_some_and(|v| v != &run.session)
                || keys.run_id.as_ref().is_some_and(|v| v != &run.id)
            {
                return None;
            }
            matched(active)
        }))
    }

    pub(super) fn business_log(&self, entry: Diagnostic, at: SystemTime) -> LogRecord {
        let (severity_number, severity_text) = match entry.level {
            Level::Debug => (5, "DEBUG"),
            Level::Info => (9, "INFO"),
            Level::Warn => (13, "WARN"),
            Level::Error => (17, "ERROR"),
        };
        let mut attributes = vec![
            text("code.namespace", entry.module),
            count("code.line.number", entry.line.into()),
            text("codeagent.log.source", "business"),
        ];
        if let Some(reason) = entry.error_type {
            attributes.push(text("error.type", reason));
        }
        for (key, value) in entry.measurements {
            attributes.push(count(key, value));
        }
        let mut record = LogRecord {
            time_unix_nano: nanos(at),
            observed_time_unix_nano: crate::signals::now(),
            severity_number,
            severity_text: severity_text.into(),
            event_name: format!(
                "codeagent.business.{}",
                entry
                    .module
                    .split("::")
                    .next()
                    .unwrap_or("core")
                    .trim_start_matches("codeagent_plugin_")
            ),
            body: Some(AnyValue {
                value: Some(Value::StringValue(entry.description.into())),
            }),
            ..Default::default()
        };
        if let Some(span) = self.business_span(&entry.keys) {
            record.trace_id.clone_from(&span.trace_id);
            record.span_id.clone_from(&span.span_id);
            record.flags = span.flags & 255;
            attributes.push(text("codeagent.operation", &span.name));
            attributes.extend(
                span.attributes
                    .iter()
                    .filter(|a| {
                        matches!(
                            a.key.as_str(),
                            "session.id"
                                | "gen_ai.conversation.id"
                                | "codeagent.session.id"
                                | "codeagent.run.id"
                                | "codeagent.turn.id"
                        )
                    })
                    .cloned(),
            );
        }
        // Do not copy tool call IDs, provider message IDs or approval keys to OTLP.
        for (key, value) in [
            ("session.id", entry.keys.session_id),
            ("codeagent.run.id", entry.keys.run_id),
            ("codeagent.turn.id", entry.keys.turn_id),
        ] {
            if let Some(value) = value
                && !attributes.iter().any(|a| a.key == key)
                && crate::wire::valid_id(&value)
            {
                attributes.push(text(key, &value));
            }
        }
        record.attributes = attributes;
        record
    }
}

#[cfg(test)]
#[path = "../../tests/unit/trace/business.rs"]
mod tests;
