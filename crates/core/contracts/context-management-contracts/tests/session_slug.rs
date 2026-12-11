//! `session_slug` 的派生规则：去掉会话 ID 里的 `-` 后取前 8 个字符。
//!
//! `core-wire` 的会话结构要求 `slug` 必填，各端点都从同一个函数取这个值，因此规则单独锁住。

use context_management_contracts::session_slug;

#[test]
fn dashes_are_removed_before_the_first_eight_characters_are_taken() {
    assert_eq!(
        session_slug("3c1d3f2e-0a4b-4c5d-8e6f-0123456789ab"),
        "3c1d3f2e"
    );
}

#[test]
fn ids_without_eight_characters_keep_their_compact_form() {
    assert_eq!(session_slug("session-1"), "session1");
    assert_eq!(session_slug("a-b-c"), "abc");
    assert_eq!(session_slug(""), "");
}

#[test]
fn ids_without_dashes_are_truncated_to_eight_characters() {
    assert_eq!(session_slug("0123456789"), "01234567");
}

#[test]
fn truncation_counts_characters_not_bytes() {
    assert_eq!(session_slug("一二三四五六七八九十"), "一二三四五六七八");
}
