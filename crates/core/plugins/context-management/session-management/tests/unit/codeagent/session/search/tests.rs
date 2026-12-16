use std::path::PathBuf;

use super::*;
use serde_json::json;

fn candidate(id: &str, title: &str) -> SearchCandidate {
    SearchCandidate {
        log: SessionLogEntry {
            session_id: SessionId::from(id),
            transcript_path: PathBuf::from("/t"),
            cwd: None,
            title: Some(title.into()),
            first_prompt: None,
            updated_at: None,
        },
        tag: None,
        excerpt: String::new(),
    }
}

/// 候选的会话 ID，按顺序。
fn ids(candidates: &[SearchCandidate]) -> Vec<&str> {
    candidates
        .iter()
        .map(|candidate| candidate.log.session_id.as_str())
        .collect()
}

/// 带一段文本的 user 消息条目（读取形态，无投影信封）。
fn text_entry(text: &str) -> EntryValue {
    json!({"type":"user","uuid":"u","timestamp":"t","cwd":"/w","message":{"id":"m","role":"user","content":[{"type":"text","text":text}]}})
}

#[test]
fn prefilter_puts_matches_first_and_pads_to_the_limit() {
    let mut candidates: Vec<_> = (0..150)
        .map(|i| candidate(&format!("s{i}"), "filler"))
        .collect();
    candidates.push(candidate("hit", "Fix login flow"));
    let out = prefilter("login", candidates);
    assert_eq!(out.len(), MAX_SESSIONS_TO_SEARCH);
    assert_eq!(out[0].log.session_id.as_str(), "hit");
    assert_eq!(out[1].log.session_id.as_str(), "s0");
}

#[test]
fn excerpt_truncates_at_2000_chars_with_an_ellipsis() {
    let long = "x".repeat(2500);
    let entry = serde_json::json!({"type":"user","uuid":"u","timestamp":"t","cwd":"/w","message":{"id":"m","role":"user","content":[{"type":"text","text":long}]}});
    let excerpt = excerpt_from_entries(&[entry]);
    assert_eq!(excerpt.chars().count(), MAX_TRANSCRIPT_CHARS + 1);
    assert!(excerpt.ends_with('…'));
}

#[test]
fn search_limits_are_the_design_constants() {
    assert_eq!(MAX_SESSIONS_TO_SEARCH, 100);
    assert_eq!(MAX_TRANSCRIPT_CHARS, 2000);
}

#[test]
fn prefilter_matches_title_tag_first_prompt_and_excerpt_case_insensitively() {
    let mut by_tag = candidate("tag", "plain");
    by_tag.tag = Some("Work: LOGIN".into());
    let mut by_prompt = candidate("prompt", "plain");
    by_prompt.log.first_prompt = Some("fix the Login page".into());
    let mut by_excerpt = candidate("excerpt", "plain");
    by_excerpt.excerpt = "see login flow below".into();
    // 命中项按原序在前（摘录、tag、首条 prompt、标题各命中一个），未命中项按原序垫后。
    let out = prefilter(
        "Login",
        vec![
            candidate("plain", "nothing here"),
            by_excerpt,
            by_tag,
            by_prompt,
            candidate("title", "LOGIN bug"),
        ],
    );
    assert_eq!(ids(&out), ["excerpt", "tag", "prompt", "title", "plain"]);
}

#[test]
fn prefilter_keeps_every_candidate_in_order_below_the_limit() {
    // 没有命中项且不足上限：全部保留，顺序不变。
    let out = prefilter(
        "zzz",
        vec![
            candidate("c", "c"),
            candidate("a", "a"),
            candidate("b", "b"),
        ],
    );
    assert_eq!(ids(&out), ["c", "a", "b"]);
}

#[test]
fn prefilter_keeps_only_the_first_limit_matches_when_more_hit() {
    // 命中项超过上限：只留前 100 个命中项，不再补位。
    let mut candidates = vec![candidate("miss", "filler")];
    candidates.extend((0..101).map(|i| candidate(&format!("h{i}"), "login")));
    candidates.push(candidate("miss2", "filler"));
    let out = prefilter("login", candidates);
    assert_eq!(out.len(), MAX_SESSIONS_TO_SEARCH);
    assert_eq!(ids(&out)[0], "h0");
    assert_eq!(ids(&out)[99], "h99");
}

#[test]
fn excerpt_joins_text_blocks_in_order_and_skips_other_entries() {
    let entries = [
        // init 条目：不投影为消息。
        json!({"type":"system","subtype":"init","uuid":"init","timestamp":"t","cwd":"/w"}),
        // 文本块按顺序拼接；工具调用块与空文本块不参与。
        json!({"type":"user","uuid":"u1","timestamp":"t","cwd":"/w","message":{"id":"m1","role":"user","content":[{"type":"text","text":"first"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}},{"type":"text","text":""},{"type":"text","text":"second"}]}}),
        // 回退边界与摘要条目：不投影为消息。
        json!({"type":"system","uuid":"b","timestamp":"t","cwd":"/w","subtype":"revert_boundary"}),
        json!({"type":"summary","uuid":"s","leafUuid":"u1","summary":"x"}),
        json!({"type":"assistant","uuid":"a1","timestamp":"t","cwd":"/w","message":{"id":"m2","type":"message","role":"assistant","content":[{"type":"thinking","thinking":"plan"},{"type":"text","text":"third"}]}}),
        // 没有文本块的消息。
        json!({"type":"user","uuid":"u2","timestamp":"t","cwd":"/w","message":{"id":"m3","role":"user","content":[{"type":"image","value":"i"}]}}),
    ];
    assert_eq!(excerpt_from_entries(&entries), "first\nsecond\nthird");
    assert_eq!(excerpt_from_entries(&[]), "");
}

#[test]
fn excerpt_counts_chars_and_leaves_a_text_at_the_limit_alone() {
    // 截断按字符计（`é` 在 UTF-8 里占两个字节），落在字符边界上。
    let exact = "é".repeat(MAX_TRANSCRIPT_CHARS);
    let at_limit = excerpt_from_entries(&[text_entry(&exact)]);
    assert_eq!(at_limit.chars().count(), MAX_TRANSCRIPT_CHARS);
    assert!(!at_limit.ends_with('…'));
    // 多出一个字符：截到 2000 个字符并追加省略号。
    let over = excerpt_from_entries(&[text_entry(&format!("{exact}x"))]);
    assert_eq!(over.chars().count(), MAX_TRANSCRIPT_CHARS + 1);
    assert!(over.starts_with(&exact));
    assert_eq!(over.chars().last(), Some('…'));
    // 分隔符也计入：两段文本连分隔符恰好 2000 个字符时不再追加省略号。
    let head = "a".repeat(MAX_TRANSCRIPT_CHARS / 2 - 1);
    let at_limit = excerpt_from_entries(&[
        text_entry(&head),
        text_entry(&"b".repeat(MAX_TRANSCRIPT_CHARS / 2)),
    ]);
    assert_eq!(at_limit.chars().count(), MAX_TRANSCRIPT_CHARS);
    assert!(!at_limit.ends_with('…'));
    // 分隔符之后多出一个字符：第二段只留前 1000 个字符。
    let over = excerpt_from_entries(&[
        text_entry(&head),
        text_entry(&"b".repeat(MAX_TRANSCRIPT_CHARS / 2 + 1)),
    ]);
    assert_eq!(
        over,
        format!("{head}\n{}", "b".repeat(MAX_TRANSCRIPT_CHARS / 2)) + "…"
    );
}

#[test]
fn no_ranker_always_reports_that_none_is_configured() {
    let result = futures_executor::block_on(NoRanker.rank("login", &[candidate("s", "Fix login")]));
    assert_eq!(result.unwrap_err(), "no search ranker configured");
}
