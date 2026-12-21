use super::*;
use std::time::{Duration, Instant};

fn block(text: &str) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: text.into(),
        signature: None,
    }
}

#[test]
fn replay_is_bound_to_adapter_owner_workspace_and_session() {
    let mut context = CallContext::new(
        "req".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(60),
        "owner".into(),
    );
    let history = History::default();
    history.record(&context, &[block("missing")]);
    assert!(!history.contains(&context, "missing"));
    context.session_id = Some("session".into());
    context.workspace_id = Some("project".into());
    history.record(
        &context,
        &[
            block("plan"),
            ContentBlock::Thinking {
                thinking: "signed".into(),
                signature: Some("private".into()),
            },
            ContentBlock::RedactedThinking {
                data: "hidden".into(),
            },
        ],
    );
    assert!(history.contains(&context, "plan"));
    assert!(!history.contains(&context, "signed"));
    assert!(!history.contains(&context, "hidden"));
    assert!(!History::default().contains(&context, "plan"));
    let mut other = context.clone();
    other.session_id = Some("other".into());
    assert!(!history.contains(&other, "plan"));
    let mut other = context.clone();
    other.workspace_id = None;
    assert!(!history.contains(&other, "plan"));
    let mut other = context.clone();
    other.subject_id = "other".into();
    assert!(!history.contains(&other, "plan"));
    for i in 0..MAX_ENTRIES {
        history.record(&context, &[block(&i.to_string())]);
    }
    assert!(!history.contains(&context, "plan"));
}
