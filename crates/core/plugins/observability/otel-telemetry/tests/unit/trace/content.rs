use super::*;
use crate::content::{Body, Notice};
use opentelemetry_proto::tonic::common::v1::any_value::Value;

const INPUT: &str = "langfuse.observation.input";
const OUTPUT: &str = "langfuse.observation.output";

fn attr<'a>(span: &'a Span, key: &str) -> Option<&'a str> {
    let v = span
        .attributes
        .iter()
        .find(|a| a.key == key)?
        .value
        .as_ref()?
        .value
        .as_ref()?;
    if let Value::StringValue(s) = v {
        Some(s)
    } else {
        None
    }
}
fn note(n: Notice) -> Fact {
    Fact::Content(Box::new(n))
}
fn prompt(id: &str, text: &str) -> Fact {
    note(Notice::User {
        session: "s".into(),
        id: id.into(),
        prompt: true,
        text: Body::raw(text),
    })
}
fn reply(turn: &str, id: &str, text: &str, outcome: Outcome) -> [Fact; 3] {
    let op = Operation::Model {
        turn: turn.into(),
        message: id.into(),
    };
    [
        Fact::Begin(
            run("s", "r"),
            op.clone(),
            Kind::Model {
                model: None,
                provider: None,
            },
        ),
        note(Notice::Block {
            run: run("s", "r"),
            op: op.clone(),
            index: 0,
            text: Body::raw(text),
        }),
        Fact::Finish(run("s", "r"), op, outcome, Details::None),
    ]
}

#[test]
fn only_matching_prompt_and_successful_last_turn_reach_the_root() {
    let (mut tx, mut out) = crate::queue::channels(4, 8);
    let (signals, mut summaries) = tokio::sync::mpsc::channel(20);
    tx.signals = Some(signals);
    let mut traces = Traces::default();
    let mut send = |fact| assert!(traces.apply(event(fact), &tx));
    send(note(Notice::Submission {
        session: "s".into(),
        id: "m".into(),
    }));
    send(start("s", "r", "a", None));
    send(prompt("m", "question"));
    send(prompt("foreign", "unrelated"));
    for fact in reply("first", "one", "intermediate", Outcome::Completed)
        .into_iter()
        .chain(reply("last", "two", "discarded", Outcome::Abandoned))
        .chain(reply("last", "three", "answer", Outcome::Completed))
    {
        send(fact);
    }
    send(finish("s", "r"));
    let root = out.roots.try_recv().unwrap();
    assert_eq!(attr(&root, INPUT), Some("question"));
    assert_eq!(attr(&root, OUTPUT), Some("answer"));
    assert_eq!(attr(&root, "codeagent.input.source"), Some("submission_id"));
    for body in ["intermediate", "discarded", "answer"] {
        let child = out.children.try_recv().unwrap();
        assert_eq!(attr(&child, OUTPUT), Some(body));
        assert_eq!(child.parent_span_id, root.span_id);
    }
    for _ in 0..4 {
        let crate::signals::Observation::Span(summary) = summaries.try_recv().unwrap() else {
            panic!("expected span projection")
        };
        assert!(
            !summary
                .attributes
                .iter()
                .any(|a| a.key.starts_with("langfuse."))
        );
    }
}

#[test]
fn ambiguous_and_stale_prompts_and_previous_turn_do_not_leak() {
    let (tx, mut out) = crate::queue::channels(3, 4);
    let mut traces = Traces::default();
    let mut old = event(prompt("old", "stale"));
    old.tick -= Duration::from_secs(11);
    assert!(traces.apply(old, &tx));
    for fact in [
        start("s", "stale", "a", None),
        finish("s", "stale"),
        prompt("1", "a"),
        prompt("2", "b"),
        start("s", "r", "a", None),
    ]
    .into_iter()
    .chain(reply("t", "m", "prior", Outcome::Completed))
    .chain([
        note(Notice::Turn(run("s", "r"), "later".into())),
        finish("s", "r"),
    ]) {
        assert!(traces.apply(event(fact), &tx));
    }
    for _ in 0..2 {
        let root = out.roots.try_recv().unwrap();
        assert!(attr(&root, INPUT).is_none());
        assert!(attr(&root, OUTPUT).is_none());
    }
}

#[test]
fn execution_fallback_needs_a_unique_run_and_exact_invocation() {
    use tool_execution_contracts::ToolInvocationReference;
    let (tx, mut out) = crate::queue::channels(4, 4);
    let mut traces = Traces::default();
    let mut send = |fact| assert!(traces.apply(event(fact), &tx));
    let args = || Body::json(&serde_json::json!({"path":"test.txt"}));
    let invocation = ToolInvocationReference::default();
    let running = || {
        note(Notice::Running {
            session: "s".into(),
            call: "c".into(),
            name: None,
            input: args(),
            invocation: invocation.clone(),
        })
    };
    let result = |invocation, text: &str| {
        note(Notice::Returned {
            session: "s".into(),
            call: "c".into(),
            invocation,
            outcome: Outcome::Completed,
            details: Details::None,
            input: args(),
            output: Some(Body::raw(text)),
        })
    };
    send(prompt("1", "confirmed"));
    send(start("s", "r", "a", None));
    send(note(Notice::Turn(run("s", "r"), "t".into())));
    send(start("s", "second", "b", None));
    send(running());
    send(result(invocation.clone(), "ambiguous"));
    send(finish("s", "second"));
    send(running());
    send(result(
        ToolInvocationReference::default(),
        "wrong invocation",
    ));
    send(result(invocation.clone(), "test body"));
    send(finish("s", "r"));
    out.roots.try_recv().unwrap();
    let root = out.roots.try_recv().unwrap();
    let tool = out.children.try_recv().unwrap();
    assert_eq!(attr(&root, INPUT), Some("confirmed"));
    assert_eq!(
        attr(&root, "codeagent.input.source"),
        Some("confirmed_prompt_inferred")
    );
    assert_eq!(attr(&tool, INPUT), Some(r#"{"path":"test.txt"}"#));
    assert_eq!(attr(&tool, OUTPUT), Some("test body"));
    assert_eq!(tool.parent_span_id, root.span_id);
    assert!(out.children.try_recv().is_err());
}

#[test]
fn backlog_limits_memory_without_discarding_the_trace() {
    let (tx, _keep_open) = crate::queue::channels(64, 64);
    for _ in 0..32 {
        tx.children.try_send(Span::default()).unwrap();
    }
    let span = Span {
        attributes: vec![
            crate::wire::text(INPUT, "payload"),
            crate::wire::text("session.id", "s"),
        ],
        ..Default::default()
    };
    let trimmed = tx.observe(span, &tx.children, &Diagnostics::default());
    assert_eq!(attr(&trimmed, "session.id"), Some("s"));
    assert_eq!(
        attr(&trimmed, "codeagent.body.omitted"),
        Some("backpressure")
    );
    assert!(attr(&trimmed, INPUT).is_none());
}
