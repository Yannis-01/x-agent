use super::*;

#[test]
fn ordered_complete_blocks_do_not_duplicate_snapshots() {
    let mut blocks = Blocks::default();
    blocks.insert(5, Body::raw("乙"));
    blocks.insert(1, Body::raw("甲"));
    blocks.insert(1, Body::raw("甲"));
    let answer = blocks.finish().unwrap();
    assert_eq!(answer.get(), Some("甲乙"));
    assert!(!answer.truncated);
}

#[test]
fn damaged_or_oversize_bodies_are_never_claimed_to_be_complete() {
    let mut blocks = Blocks::default();
    blocks.insert(0, Body::raw("first"));
    blocks.insert(0, Body::raw("changed"));
    assert!(blocks.finish().unwrap().truncated);
    let text = "汉".repeat(LIMIT / 3 + 1);
    let body = Body::raw(&text);
    assert!(body.truncated);
    assert_eq!(body.get().unwrap().len(), LIMIT / 3 * 3);
    let args = Body::json(&serde_json::json!({"text":text}));
    assert!(args.get().is_none() && args.truncated);
}

#[test]
fn structured_and_text_secrets_are_masked() {
    let args =
        Body::json(&serde_json::json!({"extra":[{"api_key":"abcdef"}],"file":"example.txt"}));
    let value = args.render(true).unwrap();
    assert!(value.contains("example.txt") && !value.contains("abcdef"));
    let text = Body::raw("ok Authorization: Bearer example-credential password=hunter2");
    assert_eq!(text.render(false).unwrap(), "ok [REDACTED] [REDACTED]");
}
