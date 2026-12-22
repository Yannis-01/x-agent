use super::*;
use crate::{
    queue,
    trace::{Event, Fact, Kind, Run},
};
use agent_telemetry::Level;
use prost::Message;
use std::time::Instant;

fn apply(traces: &mut Traces, fact: Fact) {
    let (output, _queues) = queue::channels(8, 8);
    assert!(traces.apply(
        Event {
            fact,
            at: SystemTime::now(),
            tick: Instant::now()
        },
        &output
    ));
}
fn start(traces: &mut Traces, id: &str) -> Run {
    let run = Run {
        session: "chat".into(),
        id: id.into(),
    };
    apply(
        traces,
        Fact::Start {
            run: run.clone(),
            agent: None,
            parent: None,
        },
    );
    run
}
fn tool(traces: &mut Traces, run: &Run, call: &str) -> Operation {
    let op = Operation::Tool {
        turn: "turn".into(),
        call: call.into(),
    };
    apply(
        traces,
        Fact::Begin(run.clone(), op.clone(), Kind::Tool { name: None }),
    );
    op
}
fn log() -> Diagnostic {
    Diagnostic::new(
        Level::Warn,
        "permission_evaluation_failed",
        "codeagent_plugin_permission::evaluate",
        17,
    )
}

#[test]
fn parallel_tools_and_approvals_use_private_keys_without_exporting_them() {
    let mut traces = Traces::default();
    let run = start(&mut traces, "one");
    let op = tool(&mut traces, &run, "private+call");
    tool(&mut traces, &run, "other");
    apply(
        &mut traces,
        Fact::Asked {
            session: "chat".into(),
            call: "private+call".into(),
            request: "private+request".into(),
        },
    );
    let mut entry = log();
    entry.session_id("chat");
    entry.turn_id("turn");
    entry.call_id("private+call");
    let result = traces.business_log(entry, SystemTime::now());
    let active = &traces.runs[&run];
    assert_eq!(result.span_id, active.children[&op].span.as_span().span_id);
    assert_eq!(result.trace_id, active.root.as_span().trace_id);
    assert_eq!(result.severity_number, 13);
    assert!(
        result
            .attributes
            .iter()
            .any(|a| a.key == "codeagent.turn.id")
    );
    let mut approval = log();
    approval.session_id("chat");
    approval.approval_id("private+request");
    let approval = traces.business_log(approval, SystemTime::now());
    let pending = &active.children[&Operation::Permission("private+request".into())];
    assert_eq!(approval.span_id, pending.span.as_span().span_id);
    let mut mixed = log();
    mixed.session_id("chat");
    mixed.call_id("other");
    mixed.approval_id("private+request");
    assert!(
        traces
            .business_log(mixed, SystemTime::now())
            .span_id
            .is_empty()
    );
    for record in [approval, result] {
        assert!(!record.encode_to_vec().windows(7).any(|v| v == b"private"));
    }
}

#[test]
fn missing_or_conflicting_context_never_chooses_a_sibling_or_foreign_id() {
    let mut traces = Traces::default();
    for id in ["one", "two"] {
        let run = start(&mut traces, id);
        tool(&mut traces, &run, "same");
    }
    for session in ["chat", "elsewhere", "C:/private/key"] {
        let mut entry = log();
        entry.session_id(session);
        entry.call_id("same");
        let record = traces.business_log(entry, SystemTime::now());
        assert!(record.span_id.is_empty() && record.trace_id.is_empty());
        assert_eq!(
            record.attributes.iter().any(|a| a.key == "session.id"),
            session != "C:/private/key"
        );
    }
    let mut entry = log();
    entry.session_id("chat");
    entry.run_id("one");
    entry.turn_id("wrong");
    entry.call_id("same");
    let record = traces.business_log(entry, SystemTime::now());
    let root = traces
        .runs
        .iter()
        .find(|(run, _)| run.id == "one")
        .unwrap()
        .1
        .root
        .as_span();
    assert_eq!(record.span_id, root.span_id);
}

#[test]
fn log_only_events_do_not_fabricate_spans_or_metrics() {
    let mut traces = Traces::default();
    let (mut output, mut queues) = queue::channels(2, 2);
    output.journal = Some(Default::default());
    let mut diagnostic = log();
    diagnostic.input_tokens(Some(123));
    assert!(traces.apply(
        Event {
            fact: Fact::Business(Box::new(diagnostic)),
            at: SystemTime::now(),
            tick: Instant::now()
        },
        &output
    ));
    let mut batch = output.journal.unwrap().into_inner();
    assert!(!batch.empty());
    assert_eq!(batch.logs.len(), 1);
    assert!(
        batch
            .logs
            .pop()
            .unwrap()
            .attributes
            .iter()
            .any(|a| a.key == "gen_ai.usage.input_tokens")
    );
    assert!(batch.empty());
    assert!(queues.roots.try_recv().is_err() && queues.children.try_recv().is_err());
}
