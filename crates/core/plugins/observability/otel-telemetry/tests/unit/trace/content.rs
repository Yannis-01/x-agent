use super::*;
use crate::content::{Body, Notice};
use opentelemetry_proto::tonic::common::v1::any_value::Value;

const INPUT: &str = "gen_ai.input.messages";
const OUTPUT: &str = "gen_ai.output.messages";
const ARGUMENTS: &str = "gen_ai.tool.call.arguments";
const RESULT: &str = "gen_ai.tool.call.result";

fn message(span: &Span, key: &str) -> String {
    let json: serde_json::Value = serde_json::from_str(attr(span, key).unwrap()).unwrap();
    let item = &json[0];
    assert_eq!(json.as_array().unwrap().len(), 1);
    assert_eq!(
        item["role"],
        if key == INPUT { "user" } else { "assistant" }
    );
    assert_eq!(item["parts"][0]["type"], "text");
    item["parts"][0]["content"].as_str().unwrap().to_owned()
}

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
    assert_eq!(message(&root, INPUT), "question");
    assert_eq!(message(&root, OUTPUT), "answer");
    assert_eq!(attr(&root, "codeagent.input.source"), Some("submission_id"));
    for body in ["intermediate", "discarded", "answer"] {
        let child = out.children.try_recv().unwrap();
        assert_eq!(message(&child, OUTPUT), body);
        assert!(attr(&child, INPUT).is_none());
        assert_eq!(child.parent_span_id, root.span_id);
    }
    for _ in 0..4 {
        let crate::signals::Observation::Span(summary) = summaries.try_recv().unwrap() else {
            panic!("expected span projection")
        };
        assert_eq!(attr(&summary, "gen_ai.conversation.id"), Some("s"));
        assert!(!summary.attributes.iter().any(|a| {
            a.key.starts_with("langfuse.")
                || matches!(a.key.as_str(), INPUT | OUTPUT | ARGUMENTS | RESULT)
        }));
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
    assert_eq!(message(&root, INPUT), "confirmed");
    assert_eq!(
        attr(&root, "codeagent.input.source"),
        Some("confirmed_prompt_inferred")
    );
    assert_eq!(attr(&tool, ARGUMENTS), Some(r#"{"path":"test.txt"}"#));
    assert_eq!(attr(&tool, RESULT), Some("test body"));
    assert!(attr(&tool, INPUT).is_none() && attr(&tool, OUTPUT).is_none());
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
            crate::wire::text(OUTPUT, "response"),
            crate::wire::text(ARGUMENTS, "arguments"),
            crate::wire::text(RESULT, "result"),
            crate::wire::text("gen_ai.tool.name", "read"),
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
    for key in [INPUT, OUTPUT, ARGUMENTS, RESULT] {
        assert!(attr(&trimmed, key).is_none());
    }
    assert_eq!(attr(&trimmed, "gen_ai.tool.name"), Some("read"));
}

#[test]
fn escaped_text_keeps_valid_json_and_partial_replies_stay_off_the_root() {
    use crate::content::LIMIT;
    let text = "问🦀\n\r\t\"\\\u{00}\u{08}\u{0c}".repeat(7000);
    assert!(text.len() < LIMIT);
    let (tx, mut out) = crate::queue::channels(2, 2);
    let mut traces = Traces::default();
    for fact in [prompt("1", &text), start("s", "r", "a", None)]
        .into_iter()
        .chain(reply("t", "1", &text, Outcome::Completed))
        .chain([finish("s", "r")])
    {
        assert!(traces.apply(event(fact), &tx));
    }
    let root = out.roots.try_recv().unwrap();
    let child = out.children.try_recv().unwrap();
    for (span, field, flag) in [
        (&root, INPUT, "codeagent.input.truncated"),
        (&child, OUTPUT, "codeagent.output.truncated"),
    ] {
        let prefix = message(span, field);
        assert!(!prefix.is_empty() && prefix.len() < text.len() && text.starts_with(&prefix));
        assert!((LIMIT - 5..=LIMIT).contains(&attr(span, field).unwrap().len()));
        assert!(
            span.attributes.iter().any(|a| a.key == flag
                && a.value.as_ref().unwrap().value == Some(Value::BoolValue(true)))
        );
    }
    assert!(attr(&root, OUTPUT).is_none());
    assert!(attr(&root, "codeagent.output.source").is_none());
}
