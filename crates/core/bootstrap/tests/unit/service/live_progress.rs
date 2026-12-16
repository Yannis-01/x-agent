use super::*;

#[test]
fn utf8_preview_replaces_deltas_and_is_never_reused_for_another_run() {
    let views = LiveProgress::default();
    views.change("s", "a", "msg", |d| {
        d.text("p", "你好", false);
        d.text("p", "🌲", false);
        d.text("p", "你好🌲", true);
    });
    assert_eq!(views.get("s", Some("a")).unwrap().parts[0].text, "你好🌲");
    assert!(views.get("s", Some("b")).is_none());
    views.change("s", "a", "next", |d| {
        d.text("p", &"界".repeat(TEXT_BYTES), false)
    });
    let draft = views.get("s", Some("a")).unwrap();
    assert!(draft.truncated);
    assert_eq!(draft.parts[0].text.len(), TEXT_BYTES / 3 * 3);
    assert!(views.get("s", None).is_none());
    assert!(views.get("s", Some("a")).is_none());
    for n in 0..RUNS * 3 {
        views.change(&n.to_string(), "a", "msg", |_| {});
    }
    assert_eq!(views.0.lock().unwrap().len(), RUNS);
}

#[test]
fn tool_preview_is_bound_to_its_message_and_never_exposes_raw_output() {
    use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
    let views = LiveProgress::default();
    views.change("s", "r", "m", |d| {
        d.tools.push(Tool {
            call_id: "tool".into(),
            name: "read".into(),
            bytes: 0,
            lines: 0,
            finished: false,
        })
    });
    let send = |message: &str, size| {
        views.accepted(AcceptedProgress::ToolProgress(&ev::ToolCallProgress {
            session_id: "s".into(),
            message_id: message.into(),
            call_id: "tool".into(),
            output: "secret".into(),
            full_output: "secret".into(),
            elapsed_time: 1.0,
            line_count: 2,
            byte_count: size,
        }))
    };
    send("old", 500);
    send("m", 60);
    send("m", 40);
    let draft = views.get("s", Some("r")).unwrap();
    assert_eq!(draft.tools[0].bytes, 60);
    assert!(!serde_json::to_string(&draft).unwrap().contains("secret"));
}
