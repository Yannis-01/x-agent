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

#[test]
fn environment_substrings_override_backend_even_when_empty() {
    let model = "volcengine/DeepSeek-V4.1-Flash";
    assert!(ENVIRONMENT.declared(MODELS));
    for list in ["deepseek", "other, DEEPSEEK-v4.1-flash, ", model] {
        assert!(matches_model(model, Some(list.as_ref()), || panic!(
            "unexpected fallback"
        )));
    }
    for list in ["", "  , ", "glm, qwen", "*", "other/deepseek"] {
        assert!(!matches_model(
            model,
            Some(list.as_ref()),
            || serde_json::json!("deepseek")
        ));
    }
    assert!(matches_model(model, None, || serde_json::json!([
        "glm", "DEEPSEEK"
    ])));
    assert!(matches_model(model, None, || serde_json::json!(
        "glm, deepseek"
    )));
    assert!(!matches_model(model, None, || serde_json::Value::Null));
}
