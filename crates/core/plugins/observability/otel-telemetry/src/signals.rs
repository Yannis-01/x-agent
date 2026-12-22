//! Bounded, independent OTLP fan-out from projected notification facts.
//! No global meter, tracing subscriber, service lookup or collector dependency.
use crate::{
    diagnostics::Diagnostics,
    export::{self, Destination},
    wire::{Span, identity, text},
};
use opentelemetry_proto::tonic::{
    collector::{logs::v1::ExportLogsServiceRequest, metrics::v1::ExportMetricsServiceRequest},
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value::Value},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs},
    metrics::v1::{
        AggregationTemporality, Exemplar, Histogram, HistogramDataPoint, Metric, NumberDataPoint,
        ResourceMetrics, ScopeMetrics, Sum, exemplar, metric, number_data_point,
    },
    resource::v1::Resource,
};
use prost::Message;
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout_at},
};

const BOUNDS: &[f64] = &[
    0.01, 0.05, 0.1, 0.25, 0.5, 1., 2.5, 5., 10., 30., 60., 120., 300.,
];
const DELTA: i32 = AggregationTemporality::Delta as i32;
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}
fn get<'a>(span: &'a Span, key: &str) -> Option<&'a Value> {
    span.attributes
        .iter()
        .find(|a| a.key == key)?
        .value
        .as_ref()?
        .value
        .as_ref()
}
fn outcome(span: &Span) -> &str {
    match get(span, "codeagent.outcome") {
        Some(Value::StringValue(s)) => s,
        _ => "unknown",
    }
}

// Successful children are already visible in the trace. Emit a diagnostic summary
// per run and a separate record for exceptional outcomes, never a stream of chunks.
fn diagnostic(span: &Span, observed: u64) -> Option<LogRecord> {
    let state = outcome(span);
    let error = span.status.as_ref().is_some_and(|s| s.code == 2);
    let (severity_number, level, event, message) = if error || matches!(state, "failed" | "expired")
    {
        (
            17,
            "ERROR",
            "operation.failed",
            "An agent operation failed.",
        )
    } else if matches!(state, "abandoned" | "unknown") {
        (
            13,
            "WARN",
            "operation.incomplete",
            "An operation was interrupted or has no confirmed result.",
        )
    } else if matches!(state, "rejected" | "cancelled") {
        (
            9,
            "INFO",
            "operation.interrupted",
            "An operation was rejected or cancelled.",
        )
    } else if span.name == "agent.run" {
        (
            9,
            "INFO",
            "agent.summary",
            "Agent run diagnostics are available.",
        )
    } else {
        return None;
    };
    let mut attributes: Vec<KeyValue> = span
        .attributes
        .iter()
        .filter(|a| {
            matches!(
                a.key.as_str(),
                "session.id"
                    | "gen_ai.conversation.id"
                    | "codeagent.session.id"
                    | "codeagent.run.id"
                    | "codeagent.turn.id"
                    | "codeagent.recovery"
                    | "codeagent.outcome"
                    | "codeagent.run.usage_status"
                    | "codeagent.run.stop_reason"
                    | "codeagent.run.error_count"
                    | "codeagent.run.first_error.phase"
                    | "codeagent.run.first_error.reason"
                    | "codeagent.run.unmatched_events"
                    | "codeagent.run.dropped_children"
                    | "codeagent.run.unfinished_children"
                    | "codeagent.tool.failure"
                    | "codeagent.context.error"
                    | "codeagent.model.error"
                    | "gen_ai.request.model"
                    | "gen_ai.provider.name"
                    | "gen_ai.tool.name"
            )
        })
        .cloned()
        .collect();
    attributes.push(text("codeagent.operation", &span.name));
    Some(LogRecord {
        time_unix_nano: span.end_time_unix_nano,
        observed_time_unix_nano: observed,
        severity_number,
        severity_text: level.into(),
        event_name: format!("codeagent.{event}"),
        body: Some(AnyValue {
            value: Some(Value::StringValue(message.into())),
        }),
        attributes,
        trace_id: span.trace_id.clone(),
        span_id: span.span_id.clone(),
        flags: span.flags & 255,
        ..Default::default()
    })
}

fn sample(span: &Span, value: f64) -> Exemplar {
    Exemplar {
        time_unix_nano: span.end_time_unix_nano,
        span_id: span.span_id.clone(),
        trace_id: span.trace_id.clone(),
        value: Some(exemplar::Value::AsDouble(value)),
        ..Default::default()
    }
}

fn duration(
    points: &mut BTreeMap<(String, String), HistogramDataPoint>,
    span: &Span,
    start: u64,
    end: u64,
) {
    let point = points
        .entry((span.name.clone(), outcome(span).into()))
        .or_insert_with(|| HistogramDataPoint {
            attributes: vec![
                text("codeagent.operation", &span.name),
                text("codeagent.outcome", outcome(span)),
            ],
            start_time_unix_nano: start,
            time_unix_nano: end,
            explicit_bounds: BOUNDS.to_vec(),
            bucket_counts: vec![0; BOUNDS.len() + 1],
            ..Default::default()
        });
    let seconds = span
        .end_time_unix_nano
        .saturating_sub(span.start_time_unix_nano) as f64
        / 1e9;
    point.bucket_counts[BOUNDS.partition_point(|v| *v < seconds)] += 1;
    point.count += 1;
    *point.sum.get_or_insert(0.) += seconds;
    point.min = Some(point.min.map_or(seconds, |v| v.min(seconds)));
    if point.max.is_none_or(|v| seconds > v) {
        point.max = Some(seconds);
        point.exemplars = vec![sample(span, seconds)];
    }
}

// ID fields never become metric dimensions. The count of the histogram is
// the number of completed observations, partitioned by operation and outcome.
fn metrics(spans: &[Span], start: u64, end: u64) -> Vec<Metric> {
    let mut times = BTreeMap::new();
    let mut sums = BTreeMap::<&str, i64>::new();
    for span in spans {
        duration(&mut times, span, start, end);
        if span.name != "agent.run" {
            continue;
        }
        for (key, name) in [
            ("codeagent.run.turns", "codeagent.agent.turns"),
            ("codeagent.run.model_requests", "codeagent.model.requests"),
            ("codeagent.run.tool_calls", "codeagent.agent.tool_calls"),
            ("codeagent.run.prompt_tokens", "codeagent.tokens.input"),
            ("codeagent.run.completion_tokens", "codeagent.tokens.output"),
            ("codeagent.run.error_count", "codeagent.agent.errors"),
            (
                "codeagent.run.unmatched_events",
                "codeagent.telemetry.unmatched",
            ),
            (
                "codeagent.run.unfinished_children",
                "codeagent.telemetry.unfinished",
            ),
            (
                "codeagent.run.dropped_children",
                "codeagent.telemetry.dropped_children",
            ),
        ] {
            if let Some(Value::IntValue(v)) = get(span, key) {
                let count = sums.entry(name).or_default();
                *count = count.saturating_add(*v);
            }
        }
    }
    let mut result = vec![Metric {
        name: "codeagent.operation.duration".into(),
        unit: "s".into(),
        data: Some(metric::Data::Histogram(Histogram {
            aggregation_temporality: DELTA,
            data_points: times.into_values().collect(),
        })),
        ..Default::default()
    }];
    for (name, value) in sums {
        result.push(Metric {
            name: name.into(),
            unit: if name.starts_with("codeagent.tokens.") {
                "{token}"
            } else {
                "1"
            }
            .into(),
            data: Some(metric::Data::Sum(Sum {
                aggregation_temporality: DELTA,
                is_monotonic: true,
                data_points: vec![NumberDataPoint {
                    start_time_unix_nano: start,
                    time_unix_nano: end,
                    value: Some(number_data_point::Value::AsInt(value)),
                    ..Default::default()
                }],
            })),
            ..Default::default()
        });
    }
    result
}

fn encode_metrics(id: &(Resource, InstrumentationScope), points: Vec<Metric>) -> Vec<u8> {
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(id.0.clone()),
            scope_metrics: vec![ScopeMetrics {
                scope: Some(id.1.clone()),
                metrics: points,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
    .encode_to_vec()
}

fn encode_logs(id: &(Resource, InstrumentationScope), records: Vec<LogRecord>) -> Vec<u8> {
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(id.0.clone()),
            scope_logs: vec![ScopeLogs {
                scope: Some(id.1.clone()),
                log_records: records,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
    .encode_to_vec()
}

pub(crate) struct Encoder {
    pub id: (Resource, InstrumentationScope),
    pub start: u64,
}

impl Encoder {
    pub fn new() -> Self {
        let mut id = identity();
        id.0.attributes.push(text(
            "service.instance.id",
            &format!("{:032x}", rand::random::<u128>()),
        ));
        Self { id, start: now() }
    }

    pub fn metrics(&mut self, spans: &[Span]) -> Vec<u8> {
        let end = now().max(self.start + 1);
        let start = std::mem::replace(&mut self.start, end);
        encode_metrics(&self.id, metrics(spans, start, end))
    }

    pub fn logs(&self, spans: &[Span], records: Vec<LogRecord>) -> Option<Vec<u8>> {
        let mut records = coalesce_debug(records);
        let observed = now();
        records.extend(spans.iter().filter_map(|s| diagnostic(s, observed)));
        (!records.is_empty()).then(|| encode_logs(&self.id, records))
    }
}

// Registration bursts can contain hundreds of identical DEBUG messages. Merge
// only consecutive, unscoped diagnostics in this one bounded export batch.
// Preserve the first timestamp and never collapse measurements or span logs.
fn coalesce_debug(records: Vec<LogRecord>) -> Vec<LogRecord> {
    if records.len() < 2 {
        return records;
    }
    let mut output = Vec::with_capacity(records.len());
    let mut entries = records.into_iter().peekable();
    while let Some(mut first) = entries.next() {
        if first.severity_number == 5
            && first.trace_id.is_empty()
            && first.span_id.is_empty()
            && first.event_name.starts_with("codeagent.business.")
            && first.attributes.iter().all(|a| {
                matches!(
                    a.key.as_str(),
                    "code.namespace" | "code.line.number" | "codeagent.log.source"
                )
            })
        {
            let mut occurrences = 1;
            while entries
                .next_if(|next| {
                    next.severity_number == first.severity_number
                        && next.trace_id.is_empty()
                        && next.span_id.is_empty()
                        && next.event_name == first.event_name
                        && next.body == first.body
                        && next.attributes == first.attributes
                })
                .is_some()
            {
                occurrences += 1;
            }
            if occurrences > 1 {
                first
                    .attributes
                    .push(crate::wire::count("codeagent.log.occurrences", occurrences));
            }
        }
        output.push(first);
    }
    output
}

pub(crate) enum Observation {
    Span(Span),
    Business(LogRecord),
}

pub(crate) async fn run(
    metric_target: Option<Destination>,
    log_target: Option<Destination>,
    mut rx: mpsc::Receiver<Observation>,
    stats: &Diagnostics,
) {
    if log_target.is_none() && metric_target.is_none() {
        return;
    }
    let (mtx, mrx) = mpsc::channel(16);
    let (ltx, lrx) = mpsc::channel(16);
    let enabled = (metric_target.is_some(), log_target.is_some());
    let batch = async move {
        let mut encoder = Encoder::new();
        while let Some(first) = rx.recv().await {
            let until = Instant::now() + Duration::from_secs(1);
            let mut spans = Vec::new();
            let mut records = Vec::new();
            let mut next = Some(first);
            while let Some(item) = next {
                match item {
                    Observation::Span(span) => spans.push(span),
                    Observation::Business(log) => records.push(log),
                }
                if spans.len() + records.len() >= 64 {
                    break;
                }
                next = timeout_at(until, rx.recv()).await.ok().flatten();
            }
            if enabled.0 && !spans.is_empty() && mtx.try_send(encoder.metrics(&spans)).is_err() {
                stats.metric_failures.inc();
            }
            if enabled.1
                && let Some(body) = encoder.logs(&spans, records)
                && ltx.try_send(body).is_err()
            {
                stats.log_failures.inc();
            }
        }
    };
    tokio::join!(
        batch,
        export::send_signal(metric_target, mrx, &stats.metric_failures),
        export::send_signal(log_target, lrx, &stats.log_failures)
    );
}

#[cfg(test)]
#[path = "../tests/unit/signals.rs"]
mod tests;
