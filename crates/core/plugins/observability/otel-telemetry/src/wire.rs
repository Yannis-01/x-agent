//! OTLP encoding and GenAI attributes live here, outside the event adapters.
pub(crate) use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value::Value},
    resource::v1::Resource,
    trace::v1::{ResourceSpans, ScopeSpans, Status, span::SpanKind, status::StatusCode},
};
use prost::Message;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::trace::{Kind, Outcome, Run, Usage};

fn attr(key: &str, value: Value) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue { value: Some(value) }),
    }
}

fn text(key: &str, value: &str) -> KeyValue {
    attr(key, Value::StringValue(value.into()))
}

fn count(key: &str, value: u64) -> KeyValue {
    attr(
        key,
        Value::IntValue(i64::try_from(value).unwrap_or(i64::MAX)),
    )
}

fn nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn random_id<const N: usize>() -> Vec<u8> {
    loop {
        let mut id = [0; N];
        rand::fill(&mut id[..]);
        if id != [0; N] {
            return id.to_vec();
        }
    }
}

pub(crate) struct OpenSpan {
    span: Span,
    root_session: String,
}

impl OpenSpan {
    pub fn start(parent: Option<&Self>, run: &Run, kind: Kind, time: SystemTime) -> Self {
        let root_session = parent.map_or(&run.session, |p| &p.root_session).clone();
        let mut attributes = vec![
            text("session.id", &root_session),
            text("codeagent.run.id", &run.id),
        ];
        if root_session != run.session {
            attributes.push(text("codeagent.session.id", &run.session));
        }
        let (name, operation) = match kind {
            Kind::Agent => ("agent.run", Some("invoke_agent")),
            Kind::Context => ("context.assemble", None),
            Kind::Model { model, provider } => {
                if let Some(model) = model {
                    attributes.push(text("gen_ai.request.model", &model));
                }
                if let Some(provider) = provider {
                    attributes.push(text("gen_ai.provider.name", &provider));
                }
                ("model.reply", Some("chat"))
            }
            Kind::Tool { name } => {
                if let Some(name) = name {
                    attributes.push(text("gen_ai.tool.name", &name));
                }
                ("tool.call", Some("execute_tool"))
            }
            Kind::Permission => ("permission.request", None),
        };
        if let Some(operation) = operation {
            attributes.push(text("gen_ai.operation.name", operation));
        }
        let span = Span {
            trace_id: parent.map_or_else(random_id::<16>, |p| p.span.trace_id.clone()),
            span_id: random_id::<8>(),
            parent_span_id: parent.map(|p| p.span.span_id.clone()).unwrap_or_default(),
            name: name.into(),
            flags: 1,
            kind: SpanKind::Internal.into(),
            start_time_unix_nano: nanos(time),
            attributes,
            ..Default::default()
        };
        Self { span, root_session }
    }

    pub fn turn(mut self, id: &str) -> Self {
        self.span.attributes.push(text("codeagent.turn.id", id));
        self
    }

    pub fn usage(mut self, usage: Usage) -> Self {
        // The runtime supplies totals per run. Do not assign them to individual generations.
        self.span.attributes.extend([
            count("codeagent.run.prompt_tokens", usage.prompt),
            count("codeagent.run.completion_tokens", usage.completion),
            count("codeagent.run.model_requests", usage.models.into()),
            count("codeagent.run.tool_calls", usage.tools.into()),
        ]);
        self
    }

    pub fn finish(mut self, outcome: Outcome, time: SystemTime) -> Span {
        self.span.end_time_unix_nano = nanos(time).max(self.span.start_time_unix_nano);
        let (label, code) = match outcome {
            Outcome::Completed => ("completed", StatusCode::Ok),
            Outcome::Approved => ("approved", StatusCode::Ok),
            Outcome::Stopped => ("stopped", StatusCode::Unset),
            Outcome::Cancelled => ("cancelled", StatusCode::Unset),
            Outcome::Skipped => ("skipped", StatusCode::Unset),
            Outcome::Rejected => ("rejected", StatusCode::Error),
            Outcome::Failed => ("failed", StatusCode::Error),
            Outcome::Abandoned => ("abandoned", StatusCode::Error),
            Outcome::Expired => ("expired", StatusCode::Error),
            Outcome::Unknown => ("unknown", StatusCode::Unset),
        };
        self.span.attributes.push(text("codeagent.outcome", label));
        let message = if code == StatusCode::Error {
            label.to_owned()
        } else {
            String::new()
        };
        self.span.status = Some(Status {
            code: code.into(),
            message,
        });
        self.span
    }
}

pub(crate) fn encode(spans: Vec<Span>) -> Vec<u8> {
    let scope = InstrumentationScope {
        name: env!("CARGO_PKG_NAME").into(),
        version: env!("CARGO_PKG_VERSION").into(),
        ..Default::default()
    };
    let resource = Resource {
        attributes: vec![text("service.name", "codeagent-core")],
        ..Default::default()
    };
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(resource),
            scope_spans: vec![ScopeSpans {
                scope: Some(scope),
                spans,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
    .encode_to_vec()
}
