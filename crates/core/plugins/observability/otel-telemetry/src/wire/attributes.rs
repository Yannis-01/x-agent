//! Only typed classifications, booleans and measurements reach the wire here.
use super::{KeyValue, OpenSpan, Outcome, Status, StatusCode, Value, attr, count, text};
use crate::trace::{Details, PhaseStats, RunStats, Summary};

fn flag(key: &str, value: bool) -> KeyValue {
    attr(key, Value::BoolValue(value))
}

fn label(attributes: &mut Vec<KeyValue>, key: &str, value: Option<&'static str>) {
    if let Some(value) = value.filter(|s| !s.is_empty()) {
        attributes.push(text(key, value));
    }
}

fn usage(attributes: &mut Vec<KeyValue>, summary: &Summary, outcome: Outcome) {
    let usage = &summary.usage;
    let no_tokens = usage.prompt == 0 && usage.completion == 0;
    // AgentCompleted defaults a missing usage object to four zeros. There is
    // no presence bit to distinguish that case from a genuinely idle run.
    if !no_tokens || usage.models > 0 || usage.tools > 0 {
        attributes.extend([
            count("codeagent.run.model_requests", usage.models.into()),
            count("codeagent.run.tool_calls", usage.tools.into()),
        ]);
    }
    // Missing usage on a later model request leaves earlier totals in the
    // runtime counters. Keep non-zero contributions out of the totals series.
    let status = if summary.stop_reason == Some("unknown_usage") {
        "unknown"
    } else if matches!(
        outcome,
        Outcome::Failed | Outcome::Cancelled | Outcome::Unknown
    ) || summary.abort_requested
        || summary.instance_faulted
        || summary.error_count > 0
        || no_tokens
    {
        "unverified"
    } else {
        "reported"
    };
    attributes.push(text("codeagent.run.usage_status", status));
    if status == "reported" {
        attributes.extend([
            count("gen_ai.usage.input_tokens", usage.prompt),
            count("gen_ai.usage.output_tokens", usage.completion),
            count("codeagent.run.prompt_tokens", usage.prompt),
            count("codeagent.run.completion_tokens", usage.completion),
        ]);
    } else {
        if usage.prompt > 0 {
            attributes.push(count("codeagent.run.known_prompt_tokens", usage.prompt));
        }
        if usage.completion > 0 {
            attributes.push(count(
                "codeagent.run.known_completion_tokens",
                usage.completion,
            ));
        }
    }
}

impl OpenSpan {
    pub fn summary(mut self, summary: &Summary, outcome: Outcome) -> Self {
        if let Some(reason) = summary.failure() {
            self.span.status = Some(Status {
                code: StatusCode::Error.into(),
                message: reason.to_owned(),
            });
        }
        let attributes = &mut self.span.attributes;
        label(
            attributes,
            "codeagent.run.input_origin",
            Some(summary.origin),
        );
        label(
            attributes,
            "codeagent.run.loop_outcome",
            Some(summary.loop_outcome),
        );
        label(attributes, "codeagent.run.stop_reason", summary.stop_reason);
        attributes.extend([
            flag("codeagent.run.abort_requested", summary.abort_requested),
            flag("codeagent.run.instance_faulted", summary.instance_faulted),
            count("codeagent.run.error_count", summary.error_count),
        ]);
        if let Some(error) = &summary.first_error {
            attributes.extend([
                text("codeagent.run.first_error.phase", error.phase),
                text("codeagent.run.first_error.reason", error.reason),
                flag("codeagent.run.first_error.retryable", error.retryable),
            ]);
        }
        usage(attributes, summary, outcome);
        self
    }

    pub fn stats(mut self, stats: &RunStats) -> Self {
        let attributes = &mut self.span.attributes;
        if let Some(turns) = stats.turns {
            attributes.push(count("codeagent.run.turns", turns));
        }
        attributes.extend([
            count("codeagent.run.unmatched_events", stats.unmatched),
            count("codeagent.run.dropped_children", stats.dropped_children),
            count("codeagent.run.unfinished_children", stats.unfinished),
            count("codeagent.run.skipped_phases", stats.skipped_phases),
        ]);
        let tools = &stats.unpaired_tools;
        for (key, value) in [
            ("codeagent.run.unpaired_tools.completed", tools.completed),
            ("codeagent.run.unpaired_tools.failed", tools.failed),
            ("codeagent.run.unpaired_tools.rejected", tools.rejected),
            ("codeagent.run.unpaired_tools.cancelled", tools.cancelled),
            ("codeagent.run.unpaired_tools.skipped", tools.skipped),
            ("codeagent.run.unpaired_tools.unknown", tools.unknown),
            ("codeagent.run.unpaired_tools.other", tools.other),
        ] {
            if value > 0 {
                attributes.push(count(key, value));
            }
        }
        self
    }

    pub fn details(mut self, details: Details) -> Self {
        let attributes = &mut self.span.attributes;
        match details {
            Details::None => {}
            Details::Context {
                message_count,
                error,
            } => {
                if let Some(messages) = message_count {
                    attributes.push(count("codeagent.context.message_count", messages));
                }
                label(attributes, "codeagent.context.error", error);
            }
            Details::ModelPhase { error } => label(attributes, "codeagent.model.error", error),
            Details::Tool { failure, truncated } => {
                label(attributes, "codeagent.tool.failure", failure);
                if let Some(value) = truncated {
                    attributes.push(flag("codeagent.tool.truncated", value));
                }
            }
        }
        self
    }

    pub fn phase(mut self, stats: &PhaseStats) -> Self {
        let attributes = &mut self.span.attributes;
        if let Some(wait) = stats.first_reply_wait {
            attributes.push(attr(
                "codeagent.model.first_reply_wait_ms",
                Value::DoubleValue(wait.as_secs_f64() * 1000.0),
            ));
        }
        attributes.extend([
            count("codeagent.model.replies", stats.replies),
            count("codeagent.model.abandoned", stats.abandoned),
        ]);
        self
    }
}
