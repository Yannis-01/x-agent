use super::{ACTIVE, Context};
use opentelemetry::{
    KeyValue,
    metrics::Histogram,
    trace::{Status, TraceContextExt},
};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug)]
pub enum ToolOutcome {
    Succeeded,
    Failed,
    Rejected,
    Cancelled,
    Skipped,
    Unknown,
}

impl ToolOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Rejected => "rejected",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
            Self::Unknown => "unknown",
        }
    }
}

/// Owns one tool's terminal observation, including when the caller drops the future.
pub struct ToolObservation {
    context: Option<Context>,
}

impl ToolObservation {
    pub fn start(parent: &Context, call_id: &str, name: Option<&str>) -> Self {
        let mut context = parent.span("agent.tool.call");
        context.ids.tool_call_id = Some(call_id.to_owned());
        context.ids.tool_name = name.map(str::to_owned);
        let span = context.otel.span();
        span.set_attribute(KeyValue::new("tool_call_id", call_id.to_owned()));
        if let Some(name) = name {
            span.set_attribute(KeyValue::new("tool_name", name.to_owned()));
        }
        for (key, value) in [
            ("session_id", context.ids.session_id.as_ref()),
            ("operation_id", context.ids.operation_id.as_ref()),
            ("turn_id", context.ids.turn_id.as_ref()),
        ] {
            if let Some(value) = value {
                span.set_attribute(KeyValue::new(key, value.clone()));
            }
        }
        Self {
            context: Some(context),
        }
    }

    pub fn context(&self) -> Option<Context> {
        self.context.clone()
    }

    pub fn finish(mut self, outcome: ToolOutcome, error_code: Option<&'static str>) {
        self.end(outcome, error_code);
    }

    pub fn in_scope<T>(&self, operation: impl FnOnce() -> T) -> T {
        let _guard = self.context.as_ref().map(|ctx| ctx.otel.clone().attach());
        ACTIVE.sync_scope(self.context(), operation)
    }

    fn end(&mut self, outcome: ToolOutcome, error_code: Option<&'static str>) {
        let Some(context) = self.context.take() else {
            return;
        };
        let span = context.otel.span();
        if let Some(code) = error_code {
            span.set_attribute(KeyValue::new("error_code", code));
        }
        if matches!(
            outcome,
            ToolOutcome::Failed | ToolOutcome::Rejected | ToolOutcome::Unknown
        ) {
            span.set_status(Status::error(outcome.as_str()));
        }
        let duration = context.started.elapsed().as_secs_f64() * 1000.0;
        context.end(outcome.as_str(), duration);

        static DURATION: OnceLock<Histogram<f64>> = OnceLock::new();
        DURATION
            .get_or_init(|| {
                opentelemetry::global::meter("agent-observation")
                    .f64_histogram("agent.tool.duration_ms")
                    .with_unit("ms")
                    .build()
            })
            .record(
                duration,
                &[
                    KeyValue::new("component", context.component),
                    KeyValue::new("outcome", outcome.as_str()),
                ],
            );
    }
}

impl Drop for ToolObservation {
    fn drop(&mut self) {
        self.end(ToolOutcome::Unknown, Some("TOOL_OUTCOME_UNKNOWN"));
    }
}
