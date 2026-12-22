//! OTLP encoding and GenAI attributes live here, outside the event adapters.
mod attributes;

pub(crate) use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value::Value},
    resource::v1::Resource,
    trace::v1::{ResourceSpans, ScopeSpans, Status, span::SpanKind, status::StatusCode},
};
use prost::Message;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::trace::{Kind, Outcome, Run};

fn attr(key: &str, value: Value) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue { value: Some(value) }),
    }
}

pub(crate) fn text(key: &str, value: &str) -> KeyValue {
    attr(key, Value::StringValue(value.into()))
}

pub(crate) fn count(key: &str, value: u64) -> KeyValue {
    attr(
        key,
        Value::IntValue(i64::try_from(value).unwrap_or(i64::MAX)),
    )
}

pub(crate) fn nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(crate) fn valid_id(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && !value.starts_with('/')
        && !value.contains("..")
        && !value.contains(":/")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:/".contains(&b))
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
            // The phase times a runtime boundary. Only individual replies are chat operations.
            Kind::ModelPhase => ("model.phase", None),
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

    pub(crate) fn as_span(&self) -> &Span {
        &self.span
    }

    /// Called only at admission, before any content is attached.
    pub(crate) fn checkpoint(&self) -> Span {
        self.span.clone()
    }

    pub(crate) fn interrupted(span: Span, last_seen: u64) -> Span {
        let mut span = Self {
            span,
            root_session: String::new(),
        }
        .finish(
            Outcome::Unknown,
            UNIX_EPOCH + std::time::Duration::from_nanos(last_seen),
        );
        span.attributes
            .push(text("codeagent.recovery", "unclean_exit"));
        span
    }

    pub(crate) fn body(&mut self, input: bool, body: &crate::content::Body, json: bool) {
        let (key, trunc) = if input {
            ("langfuse.observation.input", "codeagent.input.truncated")
        } else {
            ("langfuse.observation.output", "codeagent.output.truncated")
        };
        let value = body
            .render(json)
            .filter(|s| s.len() <= crate::content::LIMIT);
        let omitted = value.is_none();
        if let Some(value) = value {
            self.span
                .attributes
                .push(attr(key, Value::StringValue(value)));
        }
        if omitted || body.truncated {
            self.span
                .attributes
                .push(attr(trunc, Value::BoolValue(true)));
        }
    }

    pub(crate) fn source(&mut self, key: &str, source: &str) {
        self.span.attributes.push(text(key, source));
    }

    pub fn turn(mut self, id: &str) -> Self {
        self.span.attributes.push(text("codeagent.turn.id", id));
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
            // Policy decisions and superseded attempts are not system failures.
            Outcome::Rejected => ("rejected", StatusCode::Unset),
            Outcome::Failed => ("failed", StatusCode::Error),
            Outcome::Abandoned => ("abandoned", StatusCode::Unset),
            Outcome::Expired => ("expired", StatusCode::Error),
            Outcome::Unknown => ("unknown", StatusCode::Unset),
        };
        self.span.attributes.push(text("codeagent.outcome", label));
        // Preserve any failure already recorded by the run summary.
        self.span.status.get_or_insert_with(|| Status {
            code: code.into(),
            message: if code == StatusCode::Error {
                label.to_owned()
            } else {
                String::new()
            },
        });
        self.span
    }
}

// Keep the release identity intact, including the optional channel and v prefix
// accepted by scripts/release_assets.py. Do not read version data at runtime.
fn safe_version(version: &str) -> bool {
    if version.len() > 128 {
        return false;
    }
    let version = version.strip_prefix('v').unwrap_or(version);
    let version = match version.split_once('-') {
        Some(("alpha" | "prod", rest)) => rest,
        Some((core, "alpha" | "prod")) => core,
        _ => version,
    };
    let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u64>().is_ok();
    if (4..=7).contains(&version.split('.').count()) && version.split('.').all(number) {
        return version
            .split('.')
            .nth(1)
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|year| (1900..=9999).contains(&year));
    }
    let mut core = version;
    if let Some((base, build)) = core.split_once('+') {
        if !valid_identifiers(build, false) {
            return false;
        }
        core = base;
    }
    if let Some((base, prerelease)) = core.split_once('-') {
        if !valid_identifiers(prerelease, true) {
            return false;
        }
        core = base;
    }
    core.split('.').count() == 3
        && core
            .split('.')
            .all(|s| number(s) && (s == "0" || !s.starts_with('0')))
}

fn valid_identifiers(list: &str, prerelease: bool) -> bool {
    list.split('.').all(|s| {
        !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !(prerelease
                && s.len() > 1
                && s.starts_with('0')
                && s.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn resource(version: Option<&str>, commit: Option<&str>) -> Resource {
    let mut attributes = vec![text("service.name", "codeagent-core")];
    if let Some(version) = version.filter(|v| safe_version(v)) {
        attributes.push(text("service.version", version));
    }
    if let Some(commit) = commit.filter(|s| {
        s.len() == 40
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        attributes.push(text("codeagent.build.commit", commit));
    }
    Resource {
        attributes,
        ..Default::default()
    }
}

pub(crate) fn identity() -> (Resource, InstrumentationScope) {
    let scope = InstrumentationScope {
        name: env!("CARGO_PKG_NAME").into(),
        version: env!("CARGO_PKG_VERSION").into(),
        ..Default::default()
    };
    let resource = resource(
        option_env!("CODEAGENT3_VERSION"),
        option_env!("CODEAGENT_BUILD_COMMIT"),
    );
    (resource, scope)
}

pub(crate) fn encode(spans: Vec<Span>) -> Vec<u8> {
    encode_with(spans, identity())
}

pub(crate) fn encode_with(mut spans: Vec<Span>, id: (Resource, InstrumentationScope)) -> Vec<u8> {
    encode_buffer(&mut spans, id)
}

// Lend the vector to prost, avoiding a second copy of the observation bodies.
pub(crate) fn encode_buffer(
    spans: &mut Vec<Span>,
    (resource, scope): (Resource, InstrumentationScope),
) -> Vec<u8> {
    let mut request = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(resource),
            scope_spans: vec![ScopeSpans {
                scope: Some(scope),
                spans: std::mem::take(spans),
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    let bytes = request.encode_to_vec();
    *spans = std::mem::take(&mut request.resource_spans[0].scope_spans[0].spans);
    bytes
}

#[cfg(test)]
#[path = "../tests/unit/wire.rs"]
mod tests;
