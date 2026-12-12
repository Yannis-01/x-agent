use super::*;

#[test]
fn parallel_tools_and_approvals_finish_out_of_order() {
    let (tx, mut result) = mpsc::channel(5);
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
        record(Fact::Finish(run("s", "r"), op(call), Outcome::Completed));
    }
    record(finish("s", "r"));
    let mut next = || result.try_recv().unwrap();
    let (right, left) = (next(), next());
    let (left_tool, right_tool, root) = (next(), next(), next());
    assert_eq!(left.parent_span_id, left_tool.span_id);
    assert_eq!(right.parent_span_id, right_tool.span_id);
    assert_eq!(left_tool.parent_span_id, root.span_id);
    assert_eq!(right_tool.parent_span_id, root.span_id);
}

#[test]
fn retirement_seals_incomplete_runs_without_inventing_totals() {
    let (tx, mut spans) = mpsc::channel(2);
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
    let agent = spans.try_recv().unwrap();
    let context = spans.try_recv().unwrap();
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
    Fact::End(run(session, key), Outcome::Completed, Usage::default())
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
    let (tx, mut result) = mpsc::channel(16);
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
        assert!(result.try_recv().unwrap().parent_span_id.is_empty());
    }
}

#[test]
fn stale_open_operations_do_not_survive_lost_completions() {
    let (tx, mut result) = mpsc::channel(8);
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
    let root = result.try_recv().unwrap();
    let child = result.try_recv().unwrap();
    assert_eq!(child.parent_span_id, root.span_id);
    assert_sealed(&root, at);
    assert_sealed(&child, at);
    assert!(result.try_recv().is_err());
}

fn assert_sealed(span: &Span, at: SystemTime) {
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    let nanos = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    assert_eq!(u128::from(span.end_time_unix_nano), nanos);
    assert_eq!(span.status.as_ref().unwrap().code, 0);
    assert!(span.attributes.iter().all(|a| !a.key.contains("tokens")));
    assert!(span.attributes.iter().any(|a| {
        a.key == "codeagent.outcome"
            && matches!(a.value.as_ref().and_then(|v| v.value.as_ref()), Some(Value::StringValue(s)) if s == "unknown")
    }));
}

fn waiting_for_approval(tx: &mpsc::Sender<Span>) -> Traces {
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
fn pending_approval_expires_only_after_25_hours_and_seals_the_entire_run() {
    let (tx, mut result) = mpsc::channel(3);
    let mut traces = waiting_for_approval(&tx);
    let deadline = traces.runs[&run("s", "r")].last + Duration::from_secs(25 * 3600);
    let at = SystemTime::now() + Duration::from_secs(25 * 3600);
    assert_eq!(traces.expire(deadline - Duration::from_secs(1), at, &tx), 0);
    assert_eq!(traces.expire(deadline, at, &tx), 1);
    assert_eq!(traces.expire(deadline, at, &tx), 0);
    let root = result.try_recv().unwrap();
    assert_eq!(root.name, "agent.run");
    assert_sealed(&root, at);
    let children = [result.try_recv().unwrap(), result.try_recv().unwrap()];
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
    let (tx, mut result) = mpsc::channel(3);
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
    let approval = result.try_recv().unwrap();
    assert_eq!(approval.name, "permission.request");
    assert_eq!(approval.status.unwrap().code, 1);
    assert_eq!(traces.expire(tick, at, &tx), 0);
    assert_eq!(traces.expire(tick + IDLE, at + IDLE, &tx), 1);
    assert_sealed(&result.try_recv().unwrap(), at + IDLE);
    assert_sealed(&result.try_recv().unwrap(), at + IDLE);
}

#[test]
fn full_queues_and_duplicate_completions_do_not_retain_runs() {
    let (tx, mut result) = mpsc::channel(1);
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
    assert_eq!(result.try_recv().unwrap().name, "agent.run");
    assert!(!traces.apply(event(finish("s", "r")), &tx));
    assert!(traces.runs.is_empty());
}

#[test]
fn ambiguous_call_ids_never_capture_an_approval() {
    let (tx, _) = mpsc::channel(1);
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
