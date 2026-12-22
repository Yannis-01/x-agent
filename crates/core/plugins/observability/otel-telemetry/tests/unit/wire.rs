use super::*;
use crate::trace::{Details, FailureInfo, PhaseStats, RunStats, Summary, Usage};
use std::time::Duration;

fn value<'a>(attrs: &'a [KeyValue], key: &str) -> Option<&'a Value> {
    attrs
        .iter()
        .find(|a| a.key == key)?
        .value
        .as_ref()?
        .value
        .as_ref()
}

fn check(attrs: &[KeyValue], expected: KeyValue) {
    assert_eq!(
        value(attrs, &expected.key),
        expected.value.as_ref().unwrap().value.as_ref(),
        "{}",
        expected.key
    );
}

fn open(kind: Kind) -> OpenSpan {
    OpenSpan::start(
        None,
        &Run {
            session: "s".into(),
            id: "r".into(),
        },
        kind,
        UNIX_EPOCH,
    )
}

fn settle(summary: &Summary, outcome: Outcome) -> Span {
    open(Kind::Agent)
        .summary(summary, outcome)
        .finish(outcome, UNIX_EPOCH)
}

#[test]
fn disabled_capture_and_oversized_arguments_are_distinct() {
    use crate::content::{Body, LIMIT};
    let mut tool = open(Kind::Tool { name: None });
    assert!(!tool.body(BodyField::ToolArguments, &Body::default()));
    assert!(value(&tool.span.attributes, "codeagent.input.truncated").is_none());
    let large = Body::json(&serde_json::json!({"data": "a".repeat(LIMIT)}));
    assert!(!tool.body(BodyField::ToolArguments, &large));
    assert!(value(&tool.span.attributes, "gen_ai.tool.call.arguments").is_none());
    check(
        &tool.span.attributes,
        attr("codeagent.input.truncated", Value::BoolValue(true)),
    );
    let result = Body::json(&serde_json::json!({"api_key": "private", "ok": true}));
    assert!(tool.body(BodyField::ToolResult, &result));
    let Some(Value::StringValue(raw)) = value(&tool.span.attributes, "gen_ai.tool.call.result")
    else {
        panic!("expected a structured result");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(raw).unwrap(),
        serde_json::json!({"api_key": "[REDACTED]", "ok": true})
    );
}

#[test]
fn core_identity_uses_only_safe_build_metadata() {
    let hash = "a123456789b123456789c123456789d123456789";
    for version in [
        "1.2.3",
        "v1.2.3-rc.1+build",
        "1.2605.04.01",
        "prod-1.2.3",
        "vprod-1.2605.04.01",
        "1.7000.21.1-alpha",
        "1.2.3-rc-",
        "v1.2.3+meta-",
    ] {
        let r = resource(Some(version), Some(hash));
        check(&r.attributes, text("service.version", version));
        check(&r.attributes, text("codeagent.build.commit", hash));
    }
    for invalid in [
        "",
        "1.2.3\n",
        "https://host/1.2.3",
        "secret",
        "1.2.3+bad/path",
        "1.2.3+data+data",
        "1.2.3.4",
        "1.2.3-01",
        "1.2.3-alpha.01",
        "2.2101.3.5-beta",
        "01.2.3",
        "1.18446744073709551616.3",
    ] {
        let r = resource(Some(invalid), Some(invalid));
        assert_eq!(r.attributes, vec![text("service.name", "codeagent-core")]);
    }
    assert!(!safe_version(&format!("1.2.3+{}", "a".repeat(128))));
    assert_eq!(
        resource(None, Some(&hash.to_uppercase())).attributes.len(),
        1
    );
    assert_eq!(resource(None, None).attributes.len(), 1);
    let request = ExportTraceServiceRequest::decode(encode(Vec::new()).as_slice()).unwrap();
    let r = &request.resource_spans[0];
    assert_eq!(
        r.resource,
        Some(resource(
            option_env!("CODEAGENT3_VERSION"),
            option_env!("CODEAGENT_BUILD_COMMIT")
        ))
    );
    assert_eq!(
        r.scope_spans[0].scope.as_ref().unwrap().version,
        env!("CARGO_PKG_VERSION")
    );
}

#[test]
fn missing_usage_never_exposes_zero_or_partial_totals() {
    for prompt in [0, 12] {
        let summary = Summary {
            stop_reason: Some("unknown_usage"),
            usage: Usage {
                prompt,
                models: 2,
                tools: 1,
                completion: 0,
            },
            ..Summary::default()
        };
        let attrs = settle(&summary, Outcome::Stopped).attributes;
        check(&attrs, text("codeagent.run.usage_status", "unknown"));
        check(&attrs, text("codeagent.run.stop_reason", "unknown_usage"));
        check(&attrs, count("codeagent.run.model_requests", 2));
        check(&attrs, count("codeagent.run.tool_calls", 1));
        assert!(value(&attrs, "codeagent.run.prompt_tokens").is_none());
        assert!(value(&attrs, "codeagent.run.completion_tokens").is_none());
        assert!(value(&attrs, "codeagent.run.known_completion_tokens").is_none());
        assert_eq!(
            value(&attrs, "codeagent.run.known_prompt_tokens").is_some(),
            prompt > 0
        );
    }
}

#[test]
fn legacy_all_zero_usage_does_not_supply_measurements() {
    for (stop_reason, status) in [(None, "unverified"), (Some("unknown_usage"), "unknown")] {
        let summary = Summary {
            stop_reason,
            ..Summary::default()
        };
        let attrs = settle(&summary, Outcome::Completed).attributes;
        check(&attrs, text("codeagent.run.usage_status", status));
        assert!(value(&attrs, "codeagent.run.model_requests").is_none());
        assert!(value(&attrs, "codeagent.run.tool_calls").is_none());
        assert!(attrs.iter().all(|a| !a.key.ends_with("_tokens")));
    }
    let summary = Summary {
        usage: Usage {
            tools: 2,
            ..Usage::default()
        },
        ..Summary::default()
    };
    let attrs = settle(&summary, Outcome::Completed).attributes;
    check(&attrs, text("codeagent.run.usage_status", "unverified"));
    check(&attrs, count("codeagent.run.model_requests", 0));
    check(&attrs, count("codeagent.run.tool_calls", 2));
    assert!(attrs.iter().all(|a| !a.key.ends_with("_tokens")));
}

#[test]
fn only_reported_usage_contributes_to_totals() {
    let mut summary = Summary {
        usage: Usage {
            models: 1,
            ..Usage::default()
        },
        ..Summary::default()
    };
    let attrs = settle(&summary, Outcome::Completed).attributes;
    check(&attrs, text("codeagent.run.usage_status", "unverified"));
    assert!(attrs.iter().all(|a| !a.key.ends_with("_tokens")));

    summary.usage.prompt = 17;
    summary.usage.completion = 5;
    let attrs = settle(&summary, Outcome::Completed).attributes;
    check(&attrs, text("codeagent.run.usage_status", "reported"));
    check(&attrs, count("codeagent.run.prompt_tokens", 17));
    check(&attrs, count("codeagent.run.completion_tokens", 5));
    check(&attrs, count("gen_ai.usage.input_tokens", 17));
    check(&attrs, count("gen_ai.usage.output_tokens", 5));
    assert!(value(&attrs, "codeagent.run.known_prompt_tokens").is_none());
    for outcome in [Outcome::Failed, Outcome::Cancelled, Outcome::Completed] {
        summary.error_count = u64::from(outcome == Outcome::Completed);
        let attrs = settle(&summary, outcome).attributes;
        check(&attrs, text("codeagent.run.usage_status", "unverified"));
        check(&attrs, count("codeagent.run.known_prompt_tokens", 17));
        check(&attrs, count("codeagent.run.known_completion_tokens", 5));
        assert!(value(&attrs, "codeagent.run.prompt_tokens").is_none());
        assert!(value(&attrs, "codeagent.run.completion_tokens").is_none());
        assert!(value(&attrs, "gen_ai.usage.input_tokens").is_none());
        assert!(value(&attrs, "gen_ai.usage.output_tokens").is_none());
    }
}

#[test]
fn late_abort_preserves_loop_failure_without_marking_normal_cancellations_as_errors() {
    for (loop_outcome, expected, message) in [
        ("completed", StatusCode::Unset, ""),
        ("interrupted", StatusCode::Unset, ""),
        ("failed", StatusCode::Error, "failed"),
    ] {
        let summary = Summary {
            abort_requested: true,
            loop_outcome,
            ..Summary::default()
        };
        let span = settle(&summary, Outcome::Cancelled);
        check(&span.attributes, text("codeagent.outcome", "cancelled"));
        check(
            &span.attributes,
            text("codeagent.run.loop_outcome", loop_outcome),
        );
        let status = span.status.unwrap();
        assert_eq!(status.code(), expected, "{loop_outcome}");
        assert_eq!(status.message, message);
    }
}

#[test]
fn preserves_loop_result_and_exposes_instance_failure_even_after_completion() {
    let mut summary = Summary {
        origin: "system",
        loop_outcome: "completed",
        instance_faulted: true,
        usage: Usage {
            models: 1,
            prompt: 17,
            completion: 5,
            tools: 0,
        },
        ..Summary::default()
    };
    let fault = settle(&summary, Outcome::Completed);
    let status = fault.status.unwrap();
    assert_eq!(status.code(), StatusCode::Error);
    assert_eq!(status.message, "instance_faulted");
    check(&fault.attributes, text("codeagent.outcome", "completed"));
    check(
        &fault.attributes,
        text("codeagent.run.usage_status", "unverified"),
    );
    check(
        &fault.attributes,
        attr("codeagent.run.instance_faulted", Value::BoolValue(true)),
    );

    summary.instance_faulted = false;
    summary.abort_requested = true;
    summary.error_count = 1;
    summary.first_error = Some(FailureInfo {
        phase: "model_request",
        reason: "transient",
        retryable: true,
    });
    let cancelled = settle(&summary, Outcome::Cancelled);
    let attrs = &cancelled.attributes;
    check(attrs, text("codeagent.outcome", "cancelled"));
    check(attrs, text("codeagent.run.loop_outcome", "completed"));
    check(attrs, text("codeagent.run.input_origin", "system"));
    check(
        attrs,
        attr("codeagent.run.abort_requested", Value::BoolValue(true)),
    );
    check(
        attrs,
        text("codeagent.run.first_error.phase", "model_request"),
    );
    check(attrs, text("codeagent.run.first_error.reason", "transient"));
    check(
        attrs,
        attr(
            "codeagent.run.first_error.retryable",
            Value::BoolValue(true),
        ),
    );
}

#[test]
fn phase_timing_is_optional_and_does_not_count_as_another_chat() {
    let phase = open(Kind::ModelPhase)
        .phase(&PhaseStats {
            first_reply_wait: Some(Duration::from_micros(1250)),
            replies: 2,
            abandoned: 1,
        })
        .details(Details::ModelPhase {
            error: Some("transient"),
        })
        .finish(Outcome::Failed, UNIX_EPOCH);
    assert_eq!(phase.name, "model.phase");
    let attrs = &phase.attributes;
    assert!(value(attrs, "gen_ai.operation.name").is_none());
    check(
        attrs,
        attr(
            "codeagent.model.first_reply_wait_ms",
            Value::DoubleValue(1.25),
        ),
    );
    check(attrs, count("codeagent.model.replies", 2));
    check(attrs, count("codeagent.model.abandoned", 1));
    check(attrs, text("codeagent.model.error", "transient"));
    let missed = open(Kind::ModelPhase)
        .phase(&PhaseStats::default())
        .finish(Outcome::Unknown, UNIX_EPOCH);
    assert!(value(&missed.attributes, "codeagent.model.first_reply_wait_ms").is_none());
}

#[test]
fn unfinished_runs_report_incomplete_operations_without_inventing_usage() {
    let stats = RunStats {
        turns: None,
        unmatched: 2,
        dropped_children: 3,
        unfinished: 1,
        skipped_phases: 4,
        unpaired_tools: crate::trace::UnpairedTools {
            completed: 0,
            failed: 2,
            rejected: 3,
            cancelled: 4,
            skipped: 5,
            unknown: 6,
            other: 7,
        },
    };
    let attrs = open(Kind::Agent)
        .stats(&stats)
        .finish(Outcome::Unknown, UNIX_EPOCH)
        .attributes;
    assert!(value(&attrs, "codeagent.run.usage_status").is_none());
    assert!(value(&attrs, "codeagent.run.turns").is_none());
    check(&attrs, count("codeagent.run.unmatched_events", 2));
    check(&attrs, count("codeagent.run.dropped_children", 3));
    check(&attrs, count("codeagent.run.unfinished_children", 1));
    check(&attrs, count("codeagent.run.skipped_phases", 4));
    assert!(value(&attrs, "codeagent.run.unpaired_tools.completed").is_none());
    check(&attrs, count("codeagent.run.unpaired_tools.failed", 2));
    check(&attrs, count("codeagent.run.unpaired_tools.rejected", 3));
    check(&attrs, count("codeagent.run.unpaired_tools.cancelled", 4));
    check(&attrs, count("codeagent.run.unpaired_tools.skipped", 5));
    check(&attrs, count("codeagent.run.unpaired_tools.unknown", 6));
    check(&attrs, count("codeagent.run.unpaired_tools.other", 7));
}

#[test]
fn context_and_tool_details_distinguish_missing_values_from_zero_and_false() {
    let context = open(Kind::Context)
        .details(Details::Context {
            message_count: Some(0),
            error: None,
        })
        .finish(Outcome::Completed, UNIX_EPOCH);
    check(
        &context.attributes,
        count("codeagent.context.message_count", 0),
    );
    assert!(value(&context.attributes, "codeagent.context.error").is_none());
    let tool = open(Kind::Tool { name: None })
        .details(Details::Tool {
            failure: None,
            truncated: Some(false),
        })
        .finish(Outcome::Completed, UNIX_EPOCH);
    check(
        &tool.attributes,
        attr("codeagent.tool.truncated", Value::BoolValue(false)),
    );
    assert!(value(&tool.attributes, "codeagent.tool.failure").is_none());
}
