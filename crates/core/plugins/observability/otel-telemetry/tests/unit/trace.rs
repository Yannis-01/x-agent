use super::*;

#[path = "trace/content.rs"]
mod bodies;

#[test]
fn parallel_tools_and_approvals_finish_out_of_order() {
    let (tx, mut result) = crate::queue::channels(5, 5);
    let mut traces = Traces::default();
    let op = |call: &str| Operation::Tool {
        turn: "t".into(),
        call: call.into(),
    };
    let mut record = |fact| assert!(traces.apply(event(fact), &tx));
    record(start("s", "r", "a", None));
    for call in ["left", "right"] {
        record(Fact::Begin(
            run("s", "r"),
            op(call),
            Kind::Tool { name: None },
        ));
        record(Fact::Asked {
            session: "s".into(),
            call: call.into(),
            request: format!("req-{call}"),
        });
    }
    for call in ["right", "left"] {
        record(Fact::Resolved {
            session: "s".into(),
            request: format!("req-{call}"),
            outcome: Outcome::Approved,
        });
    }
    for call in ["left", "right"] {
        record(Fact::Finish(
            run("s", "r"),
            op(call),
            Outcome::Completed,
            Details::None,
        ));
    }
    record(finish("s", "r"));
    let mut next = || result.children.try_recv().unwrap();
    let (right, left) = (next(), next());
    let (left_tool, right_tool) = (next(), next());
    let root = result.roots.try_recv().unwrap();
    assert_eq!(left.parent_span_id, left_tool.span_id);
    assert_eq!(right.parent_span_id, right_tool.span_id);
    assert_eq!(left_tool.parent_span_id, root.span_id);
    assert_eq!(right_tool.parent_span_id, root.span_id);
}

#[test]
fn retirement_seals_incomplete_runs_without_inventing_totals() {
    let (tx, mut spans) = crate::queue::channels(2, 2);
    let mut traces = Traces::default();
    assert!(traces.apply(event(start("s", "r", "a", None)), &tx));
    assert!(traces.apply(
        event(Fact::Begin(
            run("s", "r"),
            Operation::Context("t".into()),
            Kind::Context
        )),
        &tx
    ));
    assert_eq!(traces.close(&tx, SystemTime::now()), 0);
    let agent = spans.roots.try_recv().unwrap();
    let context = spans.children.try_recv().unwrap();
    assert_eq!(context.parent_span_id, agent.span_id);
    assert!(agent.attributes.iter().all(|a| !a.key.contains("tokens")));
    assert_eq!(agent.status.unwrap().code, 0);
    assert_eq!(context.status.unwrap().code, 0);
}

fn run(session: &str, key: &str) -> Run {
    Run {
        session: session.into(),
        id: key.into(),
    }
}

fn start(session: &str, key: &str, agent: &str, parent: Option<&str>) -> Fact {
    Fact::Start {
        run: run(session, key),
        agent: Some(agent.into()),
        parent: parent.map(str::to_owned),
    }
}

fn finish(session: &str, key: &str) -> Fact {
    Fact::End(run(session, key), Outcome::Completed, Summary::default())
}

fn event(fact: Fact) -> Event {
    Event {
        fact,
        at: SystemTime::now(),
        tick: Instant::now(),
    }
}

#[test]
fn no_link_to_later_run_or_ambiguous_agent_or_reused_child() {
    let (tx, mut result) = crate::queue::channels(16, 16);
    let mut traces = Traces::default();
    for fact in [
        start("main", "r1", "agent", None),
        Fact::Created("late".into()),
        finish("main", "r1"),
        start("main", "r2", "agent", None),
        start("late", "c1", "late", Some("agent")),
        finish("late", "c1"),
        start("another", "r3", "agent", None),
        Fact::Created("child".into()),
        start("child", "c2", "child", Some("agent")),
        finish("child", "c2"),
        finish("another", "r3"),
        start("child", "c3", "child", Some("agent")),
        finish("child", "c3"),
        finish("main", "r2"),
    ] {
        assert!(traces.apply(event(fact), &tx));
    }
    assert!(traces.runs.is_empty());
    for _ in 0..6 {
        assert!(result.roots.try_recv().unwrap().parent_span_id.is_empty());
    }
}

#[test]
fn stale_open_operations_do_not_survive_lost_completions() {
    let (tx, mut result) = crate::queue::channels(8, 8);
    let mut traces = Traces::default();
    let begin = || {
        Fact::Begin(
            run("s", "r"),
            Operation::Context("turn".into()),
            Kind::Context,
        )
    };
    assert!(!traces.apply(event(begin()), &tx));
    assert!(traces.apply(event(start("s", "r", "a", None)), &tx));
    assert!(traces.apply(event(begin()), &tx));
    assert!(!traces.apply(event(begin()), &tx));
    let last = traces.runs[&run("s", "r")].last;
    let idle = Duration::from_secs(30 * 60);
    let at = SystemTime::now() + idle;
    assert_eq!(
        traces.expire(last + idle - Duration::from_secs(1), at, &tx),
        0
    );
    assert_eq!(traces.expire(last + idle, at, &tx), 1);
    assert!(!traces.apply(event(finish("s", "r")), &tx));
    let root = result.roots.try_recv().unwrap();
    let child = result.children.try_recv().unwrap();
    assert_eq!(child.parent_span_id, root.span_id);
    assert_sealed(&root, at);
    assert_sealed(&child, at);
    assert!(result.children.try_recv().is_err());
}

fn assert_sealed(span: &Span, at: SystemTime) {
    let nanos = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    assert_eq!(u128::from(span.end_time_unix_nano), nanos);
    assert_eq!(span.status.as_ref().unwrap().code, 0);
    assert!(span.attributes.iter().all(|a| !a.key.contains("tokens")));
    assert_outcome(span, "unknown");
}

fn assert_outcome(span: &Span, expected: &str) {
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    assert!(span.attributes.iter().any(|a| {
        a.key == "codeagent.outcome"
            && matches!(a.value.as_ref().and_then(|v| v.value.as_ref()), Some(Value::StringValue(s)) if s == expected)
    }));
}

fn waiting_for_approval(tx: &Output) -> Traces {
    let mut traces = Traces::default();
    for fact in [
        start("s", "r", "a", None),
        Fact::Begin(
            run("s", "r"),
            Operation::Tool {
                turn: "t".into(),
                call: "call".into(),
            },
            Kind::Tool { name: None },
        ),
        Fact::Asked {
            session: "s".into(),
            call: "call".into(),
            request: "p".into(),
        },
    ] {
        assert!(traces.apply(event(fact), tx));
    }
    traces
}

#[test]
fn approval_stays_with_its_tool_when_another_run_starts_in_the_same_session() {
    let (tx, mut spans) = crate::queue::channels(2, 3);
    let mut traces = waiting_for_approval(&tx);
    assert!(traces.apply(event(start("s", "other", "b", None)), &tx));
    let resolved = |session: &str| {
        event(Fact::Resolved {
            session: session.into(),
            request: "p".into(),
            outcome: Outcome::Approved,
        })
    };
    assert!(!traces.apply(resolved("different"), &tx));
    assert!(traces.apply(resolved("s"), &tx));
    assert!(!traces.apply(resolved("s"), &tx));
    assert!(traces.apply(event(finish("s", "r")), &tx));
    let approval = spans.children.try_recv().unwrap();
    let tool = spans.children.try_recv().unwrap();
    let root = spans.roots.try_recv().unwrap();
    assert_eq!(approval.name, "permission.request");
    assert_outcome(&approval, "approved");
    assert_eq!(approval.status.unwrap().code, 1);
    assert_eq!(approval.parent_span_id, tool.span_id);
    assert_eq!(approval.trace_id, root.trace_id);
    assert_eq!(integer(&root, "codeagent.run.unmatched_events"), Some(0));
    assert_eq!(traces.counts.unmatched_events.get(), 2);
    assert!(spans.children.try_recv().is_err());
}

#[test]
fn pending_approval_expires_only_after_25_hours_and_seals_the_entire_run() {
    let (tx, mut result) = crate::queue::channels(3, 3);
    let mut traces = waiting_for_approval(&tx);
    let deadline = traces.runs[&run("s", "r")].last + Duration::from_secs(25 * 3600);
    let at = SystemTime::now() + Duration::from_secs(25 * 3600);
    assert_eq!(traces.expire(deadline - Duration::from_secs(1), at, &tx), 0);
    assert_eq!(traces.expire(deadline, at, &tx), 1);
    assert_eq!(traces.expire(deadline, at, &tx), 0);
    let root = result.roots.try_recv().unwrap();
    assert_eq!(root.name, "agent.run");
    assert_sealed(&root, at);
    let children = [
        result.children.try_recv().unwrap(),
        result.children.try_recv().unwrap(),
    ];
    for child in &children {
        assert_sealed(child, at);
    }
    let tool = children.iter().find(|s| s.name == "tool.call").unwrap();
    let approval = children
        .iter()
        .find(|s| s.name == "permission.request")
        .unwrap();
    assert_eq!(approval.parent_span_id, tool.span_id);
    assert_eq!(tool.parent_span_id, root.span_id);
}

#[test]
fn approval_after_a_day_resumes_the_normal_idle_limit() {
    let (tx, mut result) = crate::queue::channels(3, 3);
    let mut traces = waiting_for_approval(&tx);
    let day = Duration::from_secs(24 * 3600);
    let tick = traces.runs[&run("s", "r")].last + day;
    let at = SystemTime::now() + day;
    assert_eq!(traces.expire(tick, at, &tx), 0);
    let fact = Fact::Resolved {
        session: "s".into(),
        request: "p".into(),
        outcome: Outcome::Approved,
    };
    assert!(traces.apply(Event { fact, at, tick }, &tx));
    let approval = result.children.try_recv().unwrap();
    assert_eq!(approval.name, "permission.request");
    assert_eq!(approval.status.unwrap().code, 1);
    assert_eq!(traces.expire(tick, at, &tx), 0);
    assert_eq!(traces.expire(tick + IDLE, at + IDLE, &tx), 1);
    assert_sealed(&result.roots.try_recv().unwrap(), at + IDLE);
    assert_sealed(&result.children.try_recv().unwrap(), at + IDLE);
}

#[test]
fn full_queues_and_duplicate_completions_do_not_retain_runs() {
    let (tx, mut result) = crate::queue::channels(1, 1);
    let mut traces = Traces::default();
    assert!(traces.apply(event(start("s", "r", "a", None)), &tx));
    for i in 0..=MAX_OPERATIONS {
        let begin = Fact::Begin(
            run("s", "r"),
            Operation::Context(i.to_string()),
            Kind::Context,
        );
        assert_eq!(traces.apply(event(begin), &tx), i < MAX_OPERATIONS);
    }
    assert!(!traces.apply(event(finish("s", "r")), &tx));
    assert_eq!(result.roots.try_recv().unwrap().name, "agent.run");
    assert!(!traces.apply(event(finish("s", "r")), &tx));
    assert!(traces.runs.is_empty());
}

#[test]
fn ambiguous_call_ids_never_capture_an_approval() {
    let (tx, _) = crate::queue::channels(1, 1);
    let mut traces = Traces::default();
    assert!(traces.apply(event(start("s", "r", "a", None)), &tx));
    for turn in ["t1", "t2"] {
        assert!(traces.apply(
            event(Fact::Begin(
                run("s", "r"),
                Operation::Tool {
                    turn: turn.into(),
                    call: "reused".into()
                },
                Kind::Tool { name: None }
            )),
            &tx
        ));
    }
    assert!(!traces.apply(
        event(Fact::Asked {
            session: "s".into(),
            call: "reused".into(),
            request: "p".into()
        }),
        &tx
    ));
}

fn integer(span: &Span, name: &str) -> Option<i64> {
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    let attr = span.attributes.iter().find(|a| a.key == name)?;
    match attr.value.as_ref()?.value.as_ref()? {
        Value::IntValue(n) => Some(*n),
        _ => None,
    }
}

fn context_pair(traces: &mut Traces, tx: &Output, id: &str) -> bool {
    assert!(traces.apply(
        event(Fact::Begin(
            run("s", id),
            Operation::Context("turn".into()),
            Kind::Context
        )),
        tx
    ));
    traces.apply(
        event(Fact::Finish(
            run("s", id),
            Operation::Context("turn".into()),
            Outcome::Completed,
            Details::Context {
                message_count: Some(5),
                error: None,
            },
        )),
        tx,
    )
}

#[test]
fn full_children_never_consume_summary_slots_and_losses_are_visible() {
    let (tx, mut rx) = crate::queue::channels(1, 1);
    let mut traces = Traces::default();
    assert!(traces.apply(event(start("s", "first", "a", None)), &tx));
    assert!(context_pair(&mut traces, &tx, "first"));
    assert!(!context_pair(&mut traces, &tx, "first"));
    assert!(traces.apply(event(finish("s", "first")), &tx));
    assert!(traces.apply(event(start("s", "next", "a", None)), &tx));
    assert!(!traces.apply(event(finish("s", "next")), &tx));
    assert_eq!(traces.counts.dropped_roots.get(), 1);
    assert_eq!(traces.counts.dropped_children.get(), 1);
    let root = rx.roots.try_recv().unwrap();
    let child = rx.children.try_recv().unwrap();
    assert_eq!(child.parent_span_id, root.span_id);
    assert_eq!(integer(&root, "codeagent.run.dropped_children"), Some(1));
    assert_eq!(integer(&child, "codeagent.context.message_count"), Some(5));
    assert!(traces.runs.is_empty());
}

#[test]
fn shutdown_preserves_multiple_roots_with_an_overfull_child_queue() {
    let (tx, mut rx) = crate::queue::channels(2, 1);
    let mut traces = Traces::default();
    for id in ["first", "second"] {
        assert!(traces.apply(event(start("s", id, "agent", None)), &tx));
        assert!(traces.apply(
            event(Fact::Begin(
                run("s", id),
                Operation::Context("t".into()),
                Kind::Context
            )),
            &tx
        ));
    }
    let stats = traces.counts.clone();
    assert_eq!(traces.close(&tx, SystemTime::now()), 1);
    assert_eq!(stats.dropped_roots.get(), 0);
    assert_eq!(stats.dropped_children.get(), 1);
    let mut dropped = 0;
    for _ in 0..2 {
        let root = rx.roots.try_recv().unwrap();
        dropped += integer(&root, "codeagent.run.dropped_children").unwrap();
        assert_eq!(integer(&root, "codeagent.run.unfinished_children"), Some(1));
    }
    assert_eq!(dropped, 1);
}

#[test]
fn missing_run_start_counts_instance_faults_and_failures_masked_by_abort_once() {
    let (tx, mut rx) = crate::queue::channels(4, 4);
    let mut traces = Traces::default();
    for (outcome, loop_outcome, instance_faulted) in [
        (Outcome::Completed, "completed", false),
        (Outcome::Completed, "completed", true),
        (Outcome::Cancelled, "failed", false),
        (Outcome::Failed, "failed", true),
    ] {
        let summary = Summary {
            instance_faulted,
            loop_outcome,
            abort_requested: outcome == Outcome::Cancelled,
            ..Default::default()
        };
        assert!(!traces.apply(event(Fact::End(run("s", "r"), outcome, summary)), &tx));
    }
    assert_eq!(traces.counts.unmatched_run_ends.get(), 4);
    assert_eq!(traces.counts.failed_run_ends_without_start.get(), 3);
    assert!(rx.roots.try_recv().is_err());
    assert!(rx.children.try_recv().is_err());
}

#[test]
fn unmatched_results_count_without_fabricating_operation_times() {
    let (tx, mut rx) = crate::queue::channels(2, 2);
    let mut traces = Traces::default();
    assert!(!traces.apply(
        event(Fact::End(
            run("s", "none"),
            Outcome::Failed,
            Summary::default()
        )),
        &tx
    ));
    assert_eq!(traces.counts.unmatched_run_ends.get(), 1);
    assert_eq!(traces.counts.failed_run_ends_without_start.get(), 1);
    assert!(rx.roots.try_recv().is_err());
    assert!(traces.apply(event(start("s", "r", "a", None)), &tx));
    for outcome in [Outcome::Rejected, Outcome::Cancelled, Outcome::Failed] {
        assert!(traces.apply(
            event(Fact::Finish(
                run("s", "r"),
                Operation::Tool {
                    turn: "t".into(),
                    call: "c".into()
                },
                outcome,
                Details::None
            )),
            &tx
        ));
    }
    assert!(traces.apply(
        event(Fact::Finish(
            run("s", "r"),
            Operation::ModelPhase("t".into()),
            Outcome::Skipped,
            Details::None
        )),
        &tx
    ));
    assert!(traces.apply(event(finish("s", "r")), &tx));
    let root = rx.roots.try_recv().unwrap();
    assert!(rx.children.try_recv().is_err());
    assert_eq!(traces.counts.unpaired_tools.get(), 3);
    assert_eq!(traces.counts.unmatched_events.get(), 0);
    for key in [
        "unpaired_tools.rejected",
        "unpaired_tools.cancelled",
        "unpaired_tools.failed",
        "skipped_phases",
    ] {
        assert_eq!(integer(&root, &format!("codeagent.run.{key}")), Some(1));
    }
    traces.counts.report();
    assert_eq!(traces.counts.unpaired_tools.get(), 0);
    assert_eq!(traces.counts.unmatched_run_ends.get(), 0);
}

#[test]
fn phase_wait_uses_first_observed_reply_across_retries() {
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    let (tx, mut rx) = crate::queue::channels(1, 3);
    let mut traces = Traces::default();
    let (start_tick, start_at) = (Instant::now(), SystemTime::now());
    let mut emit = |ms, fact| {
        let elapsed = Duration::from_millis(ms);
        assert!(traces.apply(
            Event {
                fact,
                at: start_at + elapsed,
                tick: start_tick + elapsed
            },
            &tx
        ));
    };
    emit(0, start("s", "r", "a", None));
    let phase = || Operation::ModelPhase("t".into());
    emit(10, Fact::Begin(run("s", "r"), phase(), Kind::ModelPhase));
    for (message, start_ms, outcome) in [
        ("m1", 100, Outcome::Abandoned),
        ("m2", 160, Outcome::Completed),
    ] {
        let op = || Operation::Model {
            turn: "t".into(),
            message: message.into(),
        };
        emit(
            start_ms,
            Fact::Begin(
                run("s", "r"),
                op(),
                Kind::Model {
                    model: None,
                    provider: None,
                },
            ),
        );
        emit(
            start_ms + 10,
            Fact::Finish(run("s", "r"), op(), outcome, Details::None),
        );
    }
    emit(
        180,
        Fact::Finish(
            run("s", "r"),
            phase(),
            Outcome::Completed,
            Details::ModelPhase { error: None },
        ),
    );
    emit(190, finish("s", "r"));
    let first = rx.children.try_recv().unwrap();
    let second = rx.children.try_recv().unwrap();
    let phase = rx.children.try_recv().unwrap();
    assert_eq!(first.parent_span_id, phase.span_id);
    assert_eq!(second.parent_span_id, phase.span_id);
    assert_eq!(first.status.unwrap().code, 0);
    assert_eq!(integer(&phase, "codeagent.model.replies"), Some(2));
    assert_eq!(integer(&phase, "codeagent.model.abandoned"), Some(1));
    let wait = phase
        .attributes
        .iter()
        .find(|kv| kv.key == "codeagent.model.first_reply_wait_ms")
        .unwrap();
    assert_eq!(
        wait.value.as_ref().unwrap().value,
        Some(Value::DoubleValue(90.0))
    );
}
